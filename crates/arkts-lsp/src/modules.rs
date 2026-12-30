//! Per-workspace OHPM defaults. Let tsrs resolve imports and check the original
//! declarations so aliases, generic instantiation and flow analysis share one program.
use serde_json::{json, Value};
use std::path::Path;
use tsrs_vfs::FS;

fn manifest(fs: &dyn FS, path: &Path) -> Option<Value> {
    arkts_sdk::parse_config(&fs.read_file(path.to_str()?)?).ok()
}

pub fn options(fs: &dyn FS, root: &Path) -> Option<Value> {
    let profile = manifest(fs, &root.join("build-profile.json5"));
    let oh_modules = root.join("oh_modules");
    let installed = fs.directory_exists(oh_modules.to_str()?);
    if profile.is_none() && !fs.file_exists(root.join("oh-package.json5").to_str()?) && !installed {
        return None;
    }
    let mut defaults =
        json!({"packageManagerType":"ohpm", "moduleResolution":"node", "noEmit":true});
    let path = |p: &Path| p.to_string_lossy().replace('\\', "/");
    if installed {
        defaults["paths"]["@module:*"] = json!([path(&oh_modules.join("*"))]);
    }
    let Some(modules) = profile.as_ref().and_then(|p| p["modules"].as_array()) else {
        return Some(defaults);
    };
    for module in modules {
        let Some(name) = module["name"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let dir = root.join(module["srcPath"].as_str().unwrap_or(name));
        let package = manifest(fs, &dir.join("oh-package.json5")).unwrap_or_default();
        let descriptor = manifest(fs, &dir.join("src/main/module.json5")).unwrap_or_default();
        let mut entries: Vec<_> = ["types", "typings", "main"]
            .iter()
            .filter_map(|key| package[key].as_str())
            .filter(|entry| !entry.is_empty())
            .map(|entry| path(&dir.join(entry)))
            .collect();
        // A source HAR/HSP may not have a built archive or package manifest yet.
        entries.extend([path(&dir.join("Index")), path(&dir)]);
        let paths = &mut defaults["paths"];
        for alias in [Some(name), descriptor["module"]["name"].as_str()]
            .into_iter()
            .flatten()
        {
            paths[format!("@module:{alias}")] = json!(entries);
            paths[format!("@module:{alias}/*")] = json!([path(&dir.join("*"))]);
        }
    }
    Some(defaults)
}
