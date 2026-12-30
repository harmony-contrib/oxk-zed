//! Exercise both directions of the JSON-RPC adapter with the real tsrs server.
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::Duration,
};
use tsrs_lsproto::{new_base_reader, new_base_writer, BaseWriter};

struct Client {
    process: Child,
    input: BaseWriter<ChildStdin>,
    replies: Receiver<Value>,
    id: usize,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn write(root: &Path, name: &str, text: &str) -> String {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    uri(&path)
}

fn uri(path: &Path) -> String {
    tsrs_ls::lsconv::file_name_to_document_uri(&path.to_string_lossy().replace('\\', "/")).0
}

fn at(uri: &str, text: &str, needle: &str) -> Value {
    let pos = arkts_services::position_at(text, text.find(needle).unwrap());
    json!({"textDocument":{"uri":uri},"position":pos})
}

impl Client {
    fn start(root: &Path, options: Value, document_changes: bool) -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_arkts-lsp"))
            .current_dir(root)
            .env_remove("SDK_HOME")
            .env_remove("OHOS_SDK_HOME")
            .env_remove("HMS_HOME")
            .env_remove("HMS_SDK_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = new_base_writer(process.stdin.take().unwrap());
        let mut output = new_base_reader(process.stdout.take().unwrap());
        let (tx, replies) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(bytes) = output.read() {
                if tx.send(serde_json::from_slice(&bytes).unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            process,
            input,
            replies,
            id: 0,
        };
        let init = client.query("initialize", json!({
            "processId":null,"rootUri":uri(root), "initializationOptions":options,
            "capabilities":{
                "workspace":{"workspaceEdit":{"documentChanges":document_changes},"fileOperations":{"willRename":true}},
                "textDocument":{"hover":{"contentFormat":["markdown"]},
                    "completion":{"completionItem":{"documentationFormat":["markdown"]}},
                    "typeDefinition":{"linkSupport":true},"diagnostic":{}}
            }
        }));
        let caps = &init["capabilities"];
        for key in [
            "implementationProvider",
            "typeDefinitionProvider",
            "callHierarchyProvider",
            "typeHierarchyProvider",
        ] {
            assert_eq!(caps[key], true, "{key}");
        }
        let filters = caps["workspace"]["fileOperations"]["willRename"]["filters"]
            .as_array()
            .unwrap();
        assert_eq!(
            filters
                .iter()
                .filter(|f| f["scheme"] == "file" && f["pattern"]["glob"] == "**/*.ets")
                .count(),
            1
        );
        client.send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
        client
    }

    fn send(&mut self, message: Value) {
        self.input
            .write(&serde_json::to_vec(&message).unwrap())
            .unwrap();
    }

    fn query(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}));
        loop {
            let reply = self.replies.recv_timeout(Duration::from_secs(60)).unwrap();
            if reply.get("method").is_some() {
                if let Some(id) = reply.get("id") {
                    self.send(json!({"jsonrpc":"2.0","id":id,"result":null}));
                }
                continue;
            }
            assert_eq!(reply["id"], self.id);
            assert!(reply.get("error").is_none(), "{method}: {reply}");
            return reply["result"].clone();
        }
    }

    fn open(&mut self, uri: &str, text: &str) {
        self.send(
            json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{
                "textDocument":{"uri":uri,"version":1,"languageId":"ets","text":text}
            }}),
        );
    }
}

#[test]
fn sdk_generics_flow_through_ohpm_and_workspace_modules() {
    let dir = tempfile::tempdir().unwrap();
    let root = &dir.path().canonicalize().unwrap();
    write(
        root,
        "tsconfig.json",
        r#"{"compilerOptions":{"paths":{"*":["./vendor/*"]}},"include":["entry/**/*.ets"]}"#,
    );
    write(root, "sdk/ets/build-tools/ets-loader/tsconfig.json", "{}");
    write(
        root,
        "sdk/ets/kits/@kit.Sample.d.ets",
        "export { box } from '@ohos.sample';",
    );
    write(
        root,
        "sdk/ets/api/@ohos.sample.d.ets",
        r#"export interface Box<T> {
  map<U>(convert: (v: T) => U): Box<U>;
  /** Read the value.
   * @syscap SystemCapability.Sample
   * @since 11
   * @deprecated since 12
   * @useinstead readValue
   * @permission ohos.permission.SAMPLE
   * @atomicservice
   * @crossplatform
   * @famodelonly
   * @stagemodelonly
   */
  get(): T;
}
export declare function box<T>(item: T): Box<T>;"#,
    );
    write(
        root,
        "build-profile.json5",
        "{modules:[{name:'shared',srcPath:'./libs/shared'}]}",
    );
    write(
        root,
        "libs/shared/oh-package.json5",
        "{name:'shared',main:'src/Index.ets'}",
    );
    write(
        root,
        "libs/shared/src/Index.ets",
        "export { wrap } from 'utils';",
    );
    write(
        root,
        "oh_modules/utils/oh-package.json5",
        "{name:'utils',types:'types.d.ets'}",
    );
    write(
        root,
        "oh_modules/utils/types.d.ets",
        "export declare function wrap<T>(value: T): T;",
    );
    let text = r#"import { box } from '@kit.Sample';
import { wrap } from '@module:shared';
const chain = box(wrap(12)).map(n => n + 1).get();
const bad: string = chain;
function test(input: string | number) {
  if (typeof input === 'string') {
    const narrowed = box(wrap(input)).get();
  }
}
@ComponentV2 struct Wrong { @State count: number = 0; build() {} }
"#;
    let main = write(root, "entry/Main.ets", text);
    let mut c = Client::start(root, json!({"ets":{"sdkPath":root.join("sdk")}}), false);
    c.open(&main, text);
    let diagnostics = c.query(
        "textDocument/diagnostic",
        json!({"textDocument":{"uri":main}}),
    );
    let items = diagnostics["items"].as_array().unwrap();
    assert!(items.iter().all(|d| d["code"] != 2307), "{items:?}");
    assert!(
        items
            .iter()
            .any(|d| d["code"] == 2322 && d["range"]["start"]["line"] == 3),
        "{items:?}"
    );
    assert!(
        items
            .iter()
            .any(|d| d["code"] == "ARKUI_STATE_DECORATOR" && d["severity"] == 1),
        "{items:?}"
    );
    for (needle, signature) in [
        ("chain =", "chain: number"),
        ("narrowed =", "narrowed: string"),
        ("map(n", "Box<number>.map<number>"),
    ] {
        let hover = c.query("textDocument/hover", at(&main, text, needle));
        assert!(
            hover["contents"]["value"]
                .as_str()
                .unwrap()
                .contains(signature),
            "{hover}"
        );
    }
    let hover = c.query("textDocument/hover", at(&main, text, "get();"));
    let list = c.query("textDocument/completion", at(&main, text, "get();"));
    let get = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["label"] == "get")
        .unwrap();
    let resolved = c.query("completionItem/resolve", get.clone());
    for docs in [&hover["contents"], &resolved["documentation"]] {
        let md = docs["value"].as_str().unwrap();
        for value in [
            "Read the value.",
            "**@syscap**",
            "SystemCapability.Sample",
            "**@since**",
            "**@permission**",
            "ohos.permission.SAMPLE",
            "**@atomicservice**",
            "**@crossplatform**",
            "**@stagemodelonly**",
            "**@famodelonly**",
            "**@deprecated**",
            "since 12",
            "**@useinstead**",
            "readValue",
        ] {
            assert!(md.contains(value), "missing {value} in {md}");
        }
    }
}

#[test]
fn cross_file_navigation_and_direct_hierarchy_edges() {
    let dir = tempfile::tempdir().unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let api = "export interface Root { work(): void }\nexport abstract class Base implements Root { abstract work(): void; }\nexport function helper(): number {return 1;}";
    let api_uri = write(root, "api.ets", api);
    let main = "import { Root as Alias, Base, helper } from './api';\nclass Leaf extends Base { work() {} }\nclass Other implements Alias { work() {} }\nconst model: Alias = new Leaf();\nfunction caller() {return helper();}";
    let main_uri = write(root, "main.ets", main);
    let mut c = Client::start(
        root,
        json!({"compilerOptions":{"packageManagerType":"ohpm","moduleResolution":"node"}}),
        false,
    );
    c.open(&main_uri, main);
    let prepared = c.query(
        "textDocument/prepareTypeHierarchy",
        at(&main_uri, main, "model:"),
    );
    assert_eq!(prepared[0]["name"], "Root", "{prepared}");
    assert_eq!(prepared[0]["kind"], 11);
    assert_eq!(prepared[0]["uri"], api_uri);
    let children = c.query("typeHierarchy/subtypes", json!({"item":prepared[0]}));
    let children = children.as_array().unwrap();
    assert_eq!(children.len(), 2, "{children:?}");
    for name in ["Base", "Other"] {
        let item = children.iter().find(|i| i["name"] == name).unwrap();
        let parents = c.query("typeHierarchy/supertypes", json!({"item":item}));
        assert_eq!(parents, json!([]));
    }
    let base = children.iter().find(|item| item["name"] == "Base").unwrap();
    let leaf = c.query(
        "textDocument/prepareTypeHierarchy",
        at(&main_uri, main, "work()"),
    );
    assert_eq!(leaf[0]["name"], "Leaf");
    assert_eq!(
        c.query("typeHierarchy/supertypes", json!({"item":leaf[0]})),
        json!([base])
    );
    assert_eq!(
        c.query("typeHierarchy/subtypes", json!({"item":base})),
        leaf
    );
    let implementation = c.query(
        "textDocument/implementation",
        at(&api_uri, api, "Base implements"),
    );
    assert!(
        implementation
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["uri"] == main_uri && l["range"]["start"]["line"] == 1),
        "{implementation}"
    );
    let definition = c.query("textDocument/typeDefinition", at(&main_uri, main, "model:"));
    assert_eq!(definition[0]["targetUri"], api_uri);
    let calls = c.query(
        "textDocument/prepareCallHierarchy",
        at(&main_uri, main, "caller()"),
    );
    let outgoing = c.query("callHierarchy/outgoingCalls", json!({"item":calls[0]}));
    assert_eq!(outgoing[0]["to"]["name"], "helper", "{outgoing}");
    let incoming = c.query(
        "callHierarchy/incomingCalls",
        json!({"item":outgoing[0]["to"]}),
    );
    assert_eq!(incoming[0]["from"]["name"], "caller", "{incoming}");
}

#[test]
fn rename_includes_unopened_exports_and_unsaved_imports_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let model = write(root, "model.ets", "export const value = 1;");
    let main = write(root, "main.ets", "");
    let barrel = write(
        root,
        "lib/index.ts",
        "// import '../model'\nexport { value } from '../model.ets';\nconst s = '../model';",
    );
    write(
        root,
        "oh_modules/dependency/source.ets",
        "export * from '../../model';",
    );
    let mut c = Client::start(
        root,
        json!({"compilerOptions":{"packageManagerType":"ohpm","moduleResolution":"node"}}),
        true,
    );
    c.open(&main, "/* 🦀 */ import { value } from './model';");
    let edit = c.query(
        "workspace/willRenameFiles",
        json!({"files":[{"oldUri":model,"newUri":uri(&root.join("src/New Model.ets"))}]}),
    );
    let docs = edit["documentChanges"].as_array().unwrap();
    assert_eq!(docs.len(), 2, "{edit}");
    for (uri, expected) in [(main, "./src/New Model"), (barrel, "../src/New Model.ets")] {
        let doc = docs
            .iter()
            .find(|d| d["textDocument"]["uri"] == uri)
            .unwrap();
        assert_eq!(doc["edits"].as_array().unwrap().len(), 1);
        assert_eq!(doc["edits"][0]["newText"], expected);
    }
}

#[test]
fn batch_move_preserves_arkts_specifiers_and_never_edits_virtual_config() {
    let dir = tempfile::tempdir().unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let api_text = "import { Thing } from './model.ets';\nimport './other';\nimport './same.ets';\nexport { Thing };";
    let sibling = write(root, "src/same.ets", "export const same = true;");
    let api = write(root, "src/api.ets", api_text);
    let model = write(root, "src/model.ets", "export class Thing {}");
    write(root, "src/other.ets", "export interface Other {}");
    let index = write(root, "src/foo/index.ets", "export class Sub {}");
    let barrel_text = "export * from './src/api';\nexport * from './src/model';\nexport * from './src/model.ets';\nexport * from './src/foo';\nexport * from './src/foo/index';\nexport * from './src/foo/index.ets';";
    let barrel = write(root, "barrel.ets", barrel_text);
    let mut c = Client::start(
        root,
        json!({"compilerOptions":{"packageManagerType":"ohpm","moduleResolution":"node"}}),
        false,
    );
    c.open(&api, api_text);
    c.open(&barrel, barrel_text);
    let edit = c.query(
        "workspace/willRenameFiles",
        json!({"files":[
            {"oldUri":api, "newUri":uri(&root.join("lib/foo.ets"))},
            {"oldUri":model, "newUri":uri(&root.join("models/value.ets"))},
            {"oldUri":sibling, "newUri":uri(&root.join("lib/same.ets"))},
            {"oldUri":index, "newUri":uri(&root.join("src/renamed/index.ets"))}
        ]}),
    );
    let changes = edit["changes"].as_object().unwrap();
    assert_eq!(changes.len(), 2, "{edit}");
    let replacements = |uri: &str| {
        let mut edits = changes[uri].as_array().unwrap().clone();
        edits.sort_by_key(|e| e["range"]["start"]["line"].as_u64());
        edits
            .into_iter()
            .map(|mut e| e["newText"].take())
            .collect::<Vec<_>>()
    };
    assert_eq!(replacements(&api), ["../models/value.ets", "../src/other"]);
    assert_eq!(
        replacements(&barrel),
        [
            "./lib/foo",
            "./models/value",
            "./models/value.ets",
            "./src/renamed",
            "./src/renamed/index",
            "./src/renamed/index.ets"
        ]
    );
}

#[test]
fn module_manifest_changes_refresh_an_sdk_free_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let root = &dir.path().canonicalize().unwrap();
    write(
        root,
        "build-profile.json5",
        "{modules: [{name:'library',srcPath:'./feature'}]}",
    );
    write(
        root,
        "feature/src/main/module.json5",
        "{module:{name:'feature',type:'shared'}}",
    );
    write(root, "feature/a.ets", "export const answer: number = 1;");
    write(root, "feature/b.ets", "export const answer: string = 's';");
    let manifest = "feature/oh-package.json5";
    write(root, manifest, "{main:'a.ets'}");
    let text = "import { answer } from '@module:feature'; const result = answer;";
    let main = write(root, "entry/main.ets", text);
    let mut c = Client::start(root, json!({}), false);
    c.open(&main, text);
    let pos = at(&main, text, "result =");
    let before = c.query("textDocument/hover", pos.clone());
    assert!(
        before["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("result: number"),
        "{before}"
    );
    let changed = write(root, manifest, "{main:'b.ets'}");
    c.send(
        json!({"jsonrpc":"2.0","method":"workspace/didChangeWatchedFiles",
        "params":{"changes":[{"uri":changed,"type":2}]}}),
    );
    let after = c.query("textDocument/hover", pos);
    assert!(
        after["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("result: string"),
        "{after}"
    );
}

#[cfg(unix)]
#[test]
fn ohpm_links_resolve_store_siblings() {
    let dir = tempfile::tempdir().unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let store = root.join("oh_modules/.ohpm/utils@1.0.0/oh_modules");
    write(
        &store,
        "utils/oh-package.json5",
        "{name:'utils',main:'Index.ets'}",
    );
    write(
        &store,
        "utils/Index.ets",
        "export { wrap } from 'libnative.so';",
    );
    write(
        &store,
        "libnative.so/oh-package.json5",
        "{name:'libnative.so',types:'./Index.d.ts'}",
    );
    write(
        &store,
        "libnative.so/Index.d.ts",
        "export declare function wrap<T>(value: T): T;",
    );
    std::os::unix::fs::symlink(store.join("utils"), root.join("oh_modules/utils")).unwrap();
    let text = "import { wrap } from 'utils'; const value = wrap(42);";
    let main = write(root, "entry/main.ets", text);
    write(root, "sdk/ets/build-tools/ets-loader/tsconfig.json", "{}");
    let mut c = Client::start(root, json!({"ets":{"sdkPath":root.join("sdk")}}), false);
    c.open(&main, text);
    let definition = c.query("textDocument/definition", at(&main, text, "'utils'"));
    assert_eq!(definition[0]["uri"], uri(&store.join("utils/Index.ets")));
    let hover = c.query("textDocument/hover", at(&main, text, "value ="));
    assert!(
        hover["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("value: 42"),
        "{hover}"
    );
}
