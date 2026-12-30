//! tsrs edits files in the current program. Virtual projects deliberately only
//! load open files and their imports, so include reverse dependencies on demand.
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::PathBuf};
use tsrs_core::tspath::{self, ComparePathsOptions};
use tsrs_lsproto::DocumentUri;
use tsrs_vfs::{FileMode, WalkDirError, FS};

pub fn supplement(
    fs: &dyn FS,
    roots: &[PathBuf],
    params: &Value,
    result: &mut Value,
    document_changes: bool,
) {
    let options = ComparePathsOptions {
        use_case_sensitive_file_names: fs.use_case_sensitive_file_names(),
        ..Default::default()
    };
    let key =
        |path: &str| tspath::get_canonical_file_name(path, options.use_case_sensitive_file_names);
    let mut targets = BTreeMap::new();
    let mut moved = BTreeMap::new();
    let mut includes_ets = false;
    for op in params["files"].as_array().into_iter().flatten() {
        let (Some(old), Some(new)) = (op["oldUri"].as_str(), op["newUri"].as_str()) else {
            continue;
        };
        if !old.starts_with("file:") || !new.starts_with("file:") {
            continue;
        }
        let old = DocumentUri(old.into()).file_name();
        let new = DocumentUri(new.into()).file_name();
        if old == new {
            continue;
        }
        includes_ets |= old.ends_with(".ets");
        moved.insert(key(&old), new.clone());
        targets.insert(key(&old), new.clone());
        let old_stem = tspath::remove_file_extension(&old);
        let new_stem = tspath::remove_file_extension(&new);
        if old.ends_with(".d.ets")
            && [".ets", ".ts", ".tsx"]
                .iter()
                .any(|ext| fs.file_exists(&format!("{old_stem}{ext}")))
        {
            continue;
        }
        targets.insert(key(old_stem), new_stem.into());
        if let Some(dir) = old_stem.strip_suffix("/index") {
            if [".ets", ".ts", ".tsx", ".d.ets", ".d.ts", ".js"]
                .iter()
                .any(|ext| fs.file_exists(&format!("{dir}{ext}")))
            {
                continue;
            }
            targets.insert(
                key(dir),
                new_stem.strip_suffix("/index").unwrap_or(new_stem).into(),
            );
        }
    }
    if !includes_ets {
        return;
    }
    // tsrs computes config edits against the injected "files" list and
    // reserialized JSON. Those ranges have no counterpart in the editor.
    let config = |uri: &str| {
        matches!(
            uri.rsplit('/').next(),
            Some("tsconfig.json" | "jsconfig.json" | ".arkts-lsp-sdk.json")
        )
    };
    if let Some(Value::Object(changes)) = result.get_mut("changes") {
        changes.retain(|uri, _| !config(uri));
    }
    if let Some(Value::Array(changes)) = result.get_mut("documentChanges") {
        changes.retain(|c| !c["textDocument"]["uri"].as_str().is_some_and(config));
    }
    for root in roots {
        let _ = tsrs_vfs::walk_dir(fs, &root.to_string_lossy(), &mut |path, entry, _| {
            let Some(entry) = entry else { return Ok(()) };
            if entry.type_().is_dir() {
                if matches!(
                    entry.name(),
                    ".git"
                        | ".hvigor"
                        | ".idea"
                        | "build"
                        | "target"
                        | "oh_modules"
                        | "node_modules"
                ) {
                    return Err(WalkDirError::SkipDir);
                }
                return Ok(());
            }
            if entry.type_().intersects(FileMode::Symlink)
                || !matches!(
                    tspath::try_get_extension_from_path(path),
                    ".ets" | ".d.ets" | ".ts" | ".d.ts" | ".tsx" | ".js" | ".jsx"
                )
            {
                return Ok(());
            }
            let Some(text) = fs.read_file(path) else {
                return Ok(());
            };
            let source = moved.get(&key(path)).map_or(path, String::as_str);
            let directory = tspath::get_directory_path(path);
            let relocated = tspath::get_directory_path(source) != directory;
            let updates = arkts_services::module_edits(path, &text, |specifier| {
                let target = tspath::get_normalized_absolute_path(specifier, &directory);
                let dest = targets.get(&key(&target));
                if dest.is_none() && !relocated {
                    return (source != path).then(|| specifier.to_owned());
                }
                Some(tspath::get_relative_path_from_file(
                    source,
                    dest.unwrap_or(&target),
                    &options,
                ))
            });
            if !updates.edits.is_empty() || !updates.unchanged.is_empty() {
                let uri = tsrs_ls::lsconv::file_name_to_document_uri(path).0;
                merge(result, &uri, updates, document_changes);
            }
            Ok(())
        });
    }
}

fn merge(
    result: &mut Value,
    uri: &str,
    updates: arkts_services::ModuleEdits,
    document_changes: bool,
) {
    let arkts_services::ModuleEdits { edits, unchanged } = updates;
    let existing = if document_changes {
        if result["documentChanges"].is_null() {
            result["documentChanges"] = json!([]);
        }
        let Some(changes) = result["documentChanges"].as_array_mut() else {
            return;
        };
        let Some(change) = changes.iter_mut().find(|c| c["textDocument"]["uri"] == uri) else {
            if !edits.is_empty() {
                changes.push(json!({"textDocument":{"uri":uri, "version":null}, "edits":edits}));
            }
            return;
        };
        &mut change["edits"]
    } else {
        if edits.is_empty() && result["changes"].get(uri).is_none() {
            return;
        }
        &mut result["changes"][uri]
    };
    if existing.is_null() {
        *existing = Value::Array(edits);
    } else if let Some(existing) = existing.as_array_mut() {
        // Native TS can emit .js for .ets. Match the ArkTS language service:
        // preserve the literal's original extension and explicit index spelling.
        existing.retain(|e| {
            !unchanged.contains(&e["range"])
                && !edits.iter().any(|edit| e["range"] == edit["range"])
        });
        existing.extend(edits);
    }
}
