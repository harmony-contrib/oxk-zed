//! Type hierarchy is built on tsrs's type-definition and reference queries.
//! Dispatch through the native server so pending edits, project selection and
//! cancellation follow the same path as other navigation requests.
use serde_json::{json, Value};
use tsrs_ast::{self as ast, Kind, Node, SymbolFlags};
use tsrs_core::{context::Context, P};
use tsrs_lsproto::DocumentUri;
use tsrs_project::Snapshot;

pub const PREPARE: &str = "textDocument/prepareTypeHierarchy";
pub const SUPERS: &str = "typeHierarchy/supertypes";
pub const SUBS: &str = "typeHierarchy/subtypes";

pub fn route(message: &mut Value) -> Result<(), String> {
    let Some(method @ (PREPARE | SUPERS | SUBS)) = message["method"].as_str() else {
        return Ok(());
    };
    let params = &message["params"];
    let (uri, position) = if method == PREPARE {
        (&params["textDocument"]["uri"], &params["position"])
    } else {
        (
            &params["item"]["uri"],
            &params["item"]["selectionRange"]["start"],
        )
    };
    if uri.as_str().is_none()
        || position["line"].as_u64().is_none()
        || position["character"].as_u64().is_none()
    {
        return Err("type hierarchy requires a document URI and position".into());
    }
    let mut query = json!({"textDocument":{"uri":uri}, "position":position});
    if method == SUBS {
        query["context"] = json!({"includeDeclaration":false});
        message["method"] = json!("textDocument/references");
    } else {
        message["method"] = json!("textDocument/typeDefinition");
    }
    message["params"] = query;
    Ok(())
}

fn item(decl: P<Node>) -> Option<Value> {
    let kind = match decl.kind() {
        Kind::InterfaceDeclaration => 11,
        Kind::ClassDeclaration if ast::is_struct_declaration(decl) => 23,
        Kind::ClassDeclaration | Kind::ClassExpression => 5,
        _ => return None,
    };
    let file = ast::get_source_file_of_node(decl)?;
    let name = decl.name()?;
    let range = |node: P<Node>| {
        let start = tsrs_scanner::get_token_pos_of_node(node, file, false);
        let end = node.end().source_offset()?;
        Some(json!({
            "start": arkts_services::position_at(file.text(), start as usize),
            "end": arkts_services::position_at(file.text(), end as usize),
        }))
    };
    Some(json!({
        "name":name.text(), "kind":kind,
        "uri": tsrs_ls::lsconv::file_name_to_document_uri(file.file_name()).0,
        "range":range(decl)?, "selectionRange":range(name)?
    }))
}

fn bases(decl: P<Node>) -> impl Iterator<Item = P<Node>> {
    ast::get_extends_heritage_clause_elements(decl)
        .iter()
        .chain(ast::get_implements_heritage_clause_elements(decl))
        .copied()
        .map(ast::get_heritage_clause_element_name)
}

fn collect(
    snapshot: &Snapshot,
    ctx: &Context,
    method: &str,
    uri: &str,
    position: &Value,
    items: &mut Vec<Value>,
) -> Option<()> {
    let uri = DocumentUri(uri.into());
    let project = snapshot.get_default_project(&uri)?;
    let program = project.get_program()?;
    let file = program.get_source_file(&uri.file_name())?;
    let position = tsrs_lsproto::Position {
        line: position["line"].as_u64()?.try_into().ok()?,
        character: position["character"].as_u64()?.try_into().ok()?,
    };
    let offset = snapshot
        .converters()
        .line_and_character_to_position(&file, position);
    let token = tsrs_ls::astnav::get_touching_property_name(file, offset);
    let decl = token.parent()?;
    if method == SUBS {
        // A reference in a body, type argument or ordinary annotation is not
        // a subtype. Only the named base of a direct heritage clause counts.
        let child = ast::find_ancestor(decl, ast::is_heritage_clause)?.parent()?;
        if bases(child).any(|base| base.end() == token.end()) {
            items.extend(item(child));
        }
    } else if method == SUPERS {
        // DevEco's ClassHierarchy.superTypes queries the checker's base types.
        // implements participates in subtypes and implementation, not getBaseTypes.
        if ast::is_class_like(decl) || ast::is_interface_declaration(decl) {
            let mut checker = program.get_type_checker_for_file(ctx, file);
            let ty = checker.get_type_at_location(decl);
            for base in checker.get_base_types(ty) {
                if let Some(symbol) = base.symbol() {
                    items.extend(symbol.declarations().iter().copied().filter_map(item));
                }
            }
        }
    } else if let Some(entry) = item(decl) {
        items.push(entry);
    } else {
        // A type-only import alias need not have its own type definition.
        let mut checker = program.get_type_checker_for_file(ctx, file);
        if let Some(mut symbol) = checker.get_symbol_at_location_exported(token) {
            if symbol.flags().intersects(SymbolFlags::Alias) {
                symbol = checker.get_aliased_symbol(symbol);
            }
            items.extend(symbol.declarations().iter().copied().filter_map(item));
        }
        if items.is_empty() {
            // Preparing on a member selects its enclosing class or interface.
            let owner = ast::find_ancestor(decl, |n| {
                ast::is_class_like(n) || ast::is_interface_declaration(n)
            })?;
            items.extend(item(owner));
        }
    }
    Some(())
}

pub fn result(snapshot: &Snapshot, ctx: &Context, request: &Value, native: &Value) -> Value {
    let method = request["method"].as_str().unwrap_or_default();
    let ctx = tsrs_project::with_checker_data_lease(ctx);
    let _lease = tsrs_project::enter_checker_data_lease(&ctx);
    let mut items = Vec::new();
    for location in native.as_array().into_iter().flatten() {
        let (uri, pos) = if let Some(uri) = location["targetUri"].as_str() {
            (uri, &location["targetSelectionRange"]["start"])
        } else if let Some(uri) = location["uri"].as_str() {
            (uri, &location["range"]["start"])
        } else {
            continue;
        };
        collect(snapshot, &ctx, method, uri, pos, &mut items);
    }
    if method == PREPARE && items.is_empty() {
        let params = &request["params"];
        if let Some(uri) = params["textDocument"]["uri"].as_str() {
            collect(snapshot, &ctx, method, uri, &params["position"], &mut items);
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    items.retain(|i| seen.insert((i["uri"].to_string(), i["selectionRange"].to_string())));
    if method == PREPARE && items.is_empty() {
        Value::Null
    } else {
        Value::Array(items)
    }
}
