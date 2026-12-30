use arkts_sdk::SdkConfig;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::SystemTime,
};
use tsrs_vfs::{Entries, FileInfo, FS};

const SDK_BASE: &str = ".arkts-lsp-sdk.json";

#[derive(Default)]
struct Configuration {
    roots: Vec<PathBuf>,
    open_files: BTreeSet<PathBuf>,
    projects: BTreeMap<PathBuf, SdkConfig>,
    options: Value,
}

/// Read-through filesystem that supplies SDK options and globals to project configs.
/// Writes always go to the host filesystem. Virtual tsconfig files are never written.
pub struct SdkFileSystem {
    inner: Arc<dyn FS>,
    cwd: PathBuf,
    configuration: RwLock<Configuration>,
}

impl SdkFileSystem {
    pub fn new(inner: Arc<dyn FS>, cwd: PathBuf) -> Self {
        Self {
            inner,
            cwd,
            configuration: RwLock::new(Configuration::default()),
        }
    }

    pub fn configure(
        &self,
        mut options: Value,
        roots: Option<Vec<PathBuf>>,
    ) -> Result<Vec<PathBuf>, String> {
        // Embedded hosts can supply a cwd different from the process working directory.
        for pointer in ["/ets/sdkPath", "/ets/hmsPath", "/typescript/tsdk"] {
            if let Some(value) = options.pointer_mut(pointer) {
                if let Some(path) = value.as_str().filter(|s| !s.is_empty()) {
                    if Path::new(path).is_relative() {
                        *value = json!(self.cwd.join(path));
                    }
                }
            }
        }
        let sdk = SdkConfig::load(&options, &self.cwd)?;
        let mut state = self.configuration.write().map_err(|e| e.to_string())?;
        if let Some(roots) = roots {
            state.roots = roots;
        }
        state.projects = state
            .roots
            .iter()
            .map(|root| {
                let mut project = sdk.clone();
                if let Some(mut defaults) = crate::modules::options(self.inner.as_ref(), root) {
                    arkts_sdk::merge(&mut defaults, &project.compiler_options);
                    project.compiler_options = defaults;
                }
                (root.clone(), project)
            })
            .collect();
        state.options = options;
        Ok(state
            .roots
            .iter()
            .flat_map(|r| [r.join("tsconfig.json"), r.join(SDK_BASE)])
            .collect())
    }

    pub(crate) fn configuration(&self) -> (Value, Vec<PathBuf>) {
        let state = self.configuration.read().unwrap();
        (state.options.clone(), state.roots.clone())
    }

    pub(crate) fn set_open(&self, path: PathBuf, open: bool) -> Vec<PathBuf> {
        let mut state = self.configuration.write().unwrap();
        let changed = if open {
            state.open_files.insert(path.clone())
        } else {
            state.open_files.remove(&path)
        };
        if !changed {
            return Vec::new();
        }
        state
            .roots
            .iter()
            .filter_map(|root| {
                let config = root.join("tsconfig.json");
                let name = config.to_str()?;
                (path.starts_with(root)
                    && !self.inner.file_exists(name)
                    && self.is_virtual(name, &state))
                .then_some(config)
            })
            .collect()
    }

    fn is_virtual(&self, path: &str, state: &Configuration) -> bool {
        let path = Path::new(path);
        let Some(root) = path.parent() else {
            return false;
        };
        state.projects.get(root).is_some_and(has_defaults)
            && (root.join(SDK_BASE) == path
                || (root.join("tsconfig.json") == path
                    && !root
                        .join("jsconfig.json")
                        .to_str()
                        .is_some_and(|name| self.inner.file_exists(name))))
    }

    fn adapt_project(
        &self,
        root: &Path,
        sdk: &SdkConfig,
        text: &str,
        state: &Configuration,
    ) -> Result<String, String> {
        let parsed = arkts_sdk::parse_config(text)?;
        if parsed.get("extends").is_none() || !has_defaults(sdk) {
            return sdk.adapt_tsconfig(text, &state.options);
        }
        // Let tsrs resolve inheritance. SDK defaults form the lowest-priority base;
        // placing those defaults directly in the child would override project bases.
        let mut sdk = sdk.clone();
        sdk.compiler_options = json!({});
        let mut adapted: Value = serde_json::from_str(&sdk.adapt_tsconfig(text, &state.options)?)
            .map_err(|e| e.to_string())?;
        let mut bases = vec![json!(root.join(SDK_BASE))];
        match adapted["extends"].clone() {
            Value::String(base) => bases.push(json!(base)),
            Value::Array(base) => bases.extend(base),
            _ => return Err("tsconfig extends must be a string or array".into()),
        }
        adapted["extends"] = json!(bases);
        serde_json::to_string(&adapted).map_err(|e| e.to_string())
    }
}

fn has_defaults(sdk: &SdkConfig) -> bool {
    !sdk.compiler_options
        .as_object()
        .is_none_or(|o| o.is_empty())
        || !sdk.declarations.is_empty()
}

impl FS for SdkFileSystem {
    fn use_case_sensitive_file_names(&self) -> bool {
        self.inner.use_case_sensitive_file_names()
    }
    fn file_exists(&self, path: &str) -> bool {
        self.inner.file_exists(path) || self.is_virtual(path, &self.configuration.read().unwrap())
    }
    fn read_file(&self, path: &str) -> Option<String> {
        let state = self.configuration.read().unwrap();
        if Path::new(path).file_name().is_some_and(|s| s == SDK_BASE)
            && self.is_virtual(path, &state)
        {
            let sdk = state.projects.get(Path::new(path).parent()?)?;
            return Some(json!({"compilerOptions":sdk.compiler_options}).to_string());
        }
        let original = self.inner.read_file(path);
        if Path::new(path)
            .file_name()
            .is_some_and(|s| s == "tsconfig.json" || s == "jsconfig.json")
        {
            let Some((root, sdk)) = state
                .projects
                .iter()
                .filter(|(root, _)| Path::new(path).starts_with(root))
                .max_by_key(|(root, _)| root.components().count())
                .filter(|(_, sdk)| {
                    !sdk.sdk_root
                        .as_ref()
                        .is_some_and(|sdk| Path::new(path).starts_with(sdk))
                })
            else {
                return original;
            };
            if let Some(text) = original.as_deref() {
                // A malformed project config must retain tsrs's own diagnostics.
                return Some(
                    self.adapt_project(root, sdk, text, &state)
                        .unwrap_or_else(|_| text.to_string()),
                );
            }
            if self.is_virtual(path, &state) {
                // Match inferred-project discovery: open documents and their imports, not an
                // implicit **/* scan of every module/build/dependency in the workspace. Keep a
                // virtual config solely to supply the SDK options and ambient declarations.
                let root = Path::new(path).parent()?;
                let files: Vec<_> = state
                    .open_files
                    .iter()
                    .filter(|file| file.starts_with(root))
                    .collect();
                return sdk
                    .adapt_tsconfig(
                        &json!({"files":files,"include":[]}).to_string(),
                        &state.options,
                    )
                    .ok();
            }
        }
        original.map(|text| {
            if path.ends_with(".ets") && text.contains("$$this") {
                arkts_services::Document::parse(text)
                    .tsrs_text()
                    .into_owned()
            } else {
                text
            }
        })
    }
    fn get_accessible_entries(&self, path: &str) -> Entries {
        let mut entries = self.inner.get_accessible_entries(path);
        if self.is_virtual(
            &Path::new(path).join("tsconfig.json").to_string_lossy(),
            &self.configuration.read().unwrap(),
        ) && !entries.files.iter().any(|name| name == "tsconfig.json")
        {
            entries.files.push("tsconfig.json".into());
        }
        entries
    }
    fn stat(&self, path: &str) -> Option<FileInfo> {
        self.inner.stat(path).or_else(|| {
            self.is_virtual(path, &self.configuration.read().unwrap())
                .then(|| FileInfo {
                    name: Path::new(path)
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    size: 0,
                    mode: tsrs_vfs::FileMode::Perm,
                    mod_time: None,
                })
        })
    }
    fn directory_exists(&self, path: &str) -> bool {
        self.inner.directory_exists(path)
    }
    fn realpath(&self, path: &str) -> String {
        self.inner.realpath(path)
    }
    fn write_file(&self, path: &str, data: &str) -> Result<(), String> {
        self.inner.write_file(path, data)
    }
    fn append_file(&self, path: &str, data: &str) -> Result<(), String> {
        self.inner.append_file(path, data)
    }
    fn remove(&self, path: &str) -> Result<(), String> {
        self.inner.remove(path)
    }
    fn chtimes(&self, path: &str, a: SystemTime, m: SystemTime) -> Result<(), String> {
        self.inner.chtimes(path, a, m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_config_is_visible_and_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let fs = SdkFileSystem::new(Arc::new(tsrs_vfs::osvfs::fs()), dir.path().into());
        fs.configure(
            json!({"compilerOptions":{"strict":true}}),
            Some(vec![dir.path().into()]),
        )
        .unwrap();
        let path = dir.path().join("tsconfig.json");
        let name = path.to_str().unwrap();
        assert!(fs.file_exists(name));
        assert_eq!(
            serde_json::from_str::<Value>(&fs.read_file(name).unwrap()).unwrap()["compilerOptions"]
                ["strict"],
            true
        );
        assert!(fs
            .get_accessible_entries(dir.path().to_str().unwrap())
            .files
            .contains(&"tsconfig.json".into()));
        assert!(!path.exists());
        fs.configure(json!({}), None).unwrap();
        assert!(!fs.file_exists(name));
    }
    #[test]
    fn virtual_project_does_not_shadow_jsconfig_or_change_explicit_roots() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("jsconfig.json");
        std::fs::write(
            &config,
            r#"{"include":["src/**/*"],"exclude":["src/generated"]}"#,
        )
        .unwrap();
        let fs = SdkFileSystem::new(Arc::new(tsrs_vfs::osvfs::fs()), dir.path().into());
        fs.configure(
            json!({"compilerOptions":{"strict":true}}),
            Some(vec![dir.path().into()]),
        )
        .unwrap();
        assert!(!fs.file_exists(dir.path().join("tsconfig.json").to_str().unwrap()));
        assert!(fs.set_open(dir.path().join("src/main.ts"), true).is_empty());
        let adapted: Value =
            serde_json::from_str(&fs.read_file(config.to_str().unwrap()).unwrap()).unwrap();
        assert_eq!(adapted["include"], json!(["src/**/*"]));
        assert_eq!(adapted["exclude"], json!(["src/generated"]));
    }
    #[test]
    fn project_inheritance_is_above_sdk_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("tsconfig.json"),
            r#"{"extends":"./base.json","compilerOptions":{"strict":false}}"#,
        )
        .unwrap();
        let fs = SdkFileSystem::new(Arc::new(tsrs_vfs::osvfs::fs()), dir.path().into());
        fs.configure(
            json!({"compilerOptions":{"skipLibCheck":true}}),
            Some(vec![dir.path().into()]),
        )
        .unwrap();
        let config: Value = serde_json::from_str(
            &fs.read_file(dir.path().join("tsconfig.json").to_str().unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(config["extends"][1], "./base.json");
        assert_eq!(config["compilerOptions"]["strict"], false);
        let base = config["extends"][0].as_str().unwrap();
        assert!(fs.file_exists(base));
        assert!(!Path::new(base).exists());
        assert_eq!(
            serde_json::from_str::<Value>(&fs.read_file(base).unwrap()).unwrap()["compilerOptions"]
                ["skipLibCheck"],
            true
        );
    }
    #[test]
    fn no_sdk_retains_project_inheritance_and_bad_configs() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("tsconfig.json");
        std::fs::write(&config, r#"{"extends":"./base.json"}"#).unwrap();
        let fs = SdkFileSystem::new(Arc::new(tsrs_vfs::osvfs::fs()), dir.path().into());
        fs.configure(json!({}), Some(vec![dir.path().into()]))
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&fs.read_file(config.to_str().unwrap()).unwrap())
                .unwrap()["extends"],
            "./base.json"
        );
        std::fs::write(&config, "null").unwrap();
        assert_eq!(fs.read_file(config.to_str().unwrap()).unwrap(), "null");
    }
    #[test]
    fn virtual_config_keeps_one_component_declaration_and_loader_globals() {
        let sdk = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../arkts-sdk/tests/fixtures/sdk-duplicate-declarations");
        let workspace = tempfile::tempdir().unwrap();
        let fs = SdkFileSystem::new(Arc::new(tsrs_vfs::osvfs::fs()), workspace.path().into());
        fs.configure(
            json!({"ets":{"sdkPath":sdk.to_string_lossy().to_string()}}),
            Some(vec![workspace.path().into()]),
        )
        .unwrap();
        fs.set_open(workspace.path().join("Index.ets"), true);
        let config = workspace.path().join("tsconfig.json");
        let adapted: Value = serde_json::from_str(
            &fs.read_file(config.to_str().unwrap())
                .expect("virtual tsconfig"),
        )
        .unwrap();
        let files = adapted["files"].as_array().expect("files");
        let normalize = |path: &Path| path.to_string_lossy().replace('\\', "/");
        let component_button = normalize(&sdk.join("ets/component/button.d.ts"));
        let loader = sdk.join("ets/build-tools/ets-loader/declarations");
        let loader_button = normalize(&loader.join("button.d.ts"));
        let loader_global = normalize(&loader.join("global.d.ts"));
        let loader_feature = normalize(&loader.join("featureability.d.ts"));
        assert_eq!(files.len(), 4, "{files:?}");
        assert!(files.iter().any(|file| file
            .as_str()
            .is_some_and(|path| path.ends_with("Index.ets"))));
        assert!(files
            .iter()
            .any(|file| file.as_str() == Some(component_button.as_str())));
        assert!(!files
            .iter()
            .any(|file| file.as_str() == Some(loader_button.as_str())));
        assert!(files
            .iter()
            .any(|file| file.as_str() == Some(loader_global.as_str())));
        assert!(files
            .iter()
            .any(|file| file.as_str() == Some(loader_feature.as_str())));
    }
}
