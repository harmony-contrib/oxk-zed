//! ArkUI state decorator rules that are independent of SDK symbol availability.
use oxc_ast::ast::{Decorator, Expression, MethodDefinitionKind};
use oxc_span::Span;
use serde_json::{json, Value};

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Owner {
    #[default]
    Other,
    Component,
    ComponentV2,
    ObservedV2,
}

#[derive(Clone, Copy)]
pub(super) enum Member {
    Property { initialized: bool },
    Method(MethodDefinitionKind),
    Static,
}

#[derive(Default)]
pub(super) struct Checks {
    pub owner: Owner,
    errors: Vec<(Span, String)>,
}

fn name<'a>(decorator: &'a Decorator<'_>) -> Option<&'a str> {
    let expr = match &decorator.expression {
        Expression::CallExpression(call) => &call.callee,
        expr => expr,
    };
    match expr {
        Expression::Identifier(id) => Some(id.name.as_str()),
        _ => None,
    }
}

fn has(decorators: &[Decorator<'_>], target: &str) -> bool {
    decorators.iter().any(|d| name(d) == Some(target))
}

impl Checks {
    pub fn enter(&mut self, decorators: &[Decorator<'_>], is_struct: bool) -> Owner {
        let outer = std::mem::take(&mut self.owner);
        for decorator in decorators {
            let Some(tag) = name(decorator) else { continue };
            let error = match tag {
                "Component" | "ComponentV2" if !is_struct => "can only decorate a struct",
                "ComponentV2"
                    if ["Component", "CustomDialog", "Reusable"]
                        .iter()
                        .any(|name| has(decorators, name)) =>
                {
                    "cannot be combined with @Component, @CustomDialog or @Reusable"
                }
                "ReusableV2" if !has(decorators, "ComponentV2") => "requires @ComponentV2",
                "ComponentV2" => {
                    self.owner = Owner::ComponentV2;
                    continue;
                }
                "Component" | "CustomDialog" => {
                    self.owner = Owner::Component;
                    continue;
                }
                "ObservedV2" if is_struct => "can only decorate a class",
                "ObservedV2" if has(decorators, "Observed") => "cannot be combined with @Observed",
                "ObservedV2" => {
                    self.owner = Owner::ObservedV2;
                    continue;
                }
                "Trace" | "Local" | "Param" | "Once" | "Event" => {
                    "must decorate an instance property"
                }
                _ => continue,
            };
            self.errors
                .push((decorator.span, format!("@{tag} {error}.")));
        }
        outer
    }

    pub fn member(&mut self, decorators: &[Decorator<'_>], member: Member) {
        let instance_property = matches!(member, Member::Property { .. });
        let mut state = None;
        for decorator in decorators {
            let Some(tag) = name(decorator) else { continue };
            let error = match tag {
                "Component" | "ComponentV2" => "can only decorate a struct",
                "ObservedV2" => "can only decorate a class",
                "Trace" if self.owner != Owner::ObservedV2 || !instance_property => {
                    "requires an instance property of an @ObservedV2 class"
                }
                "Track" if self.owner == Owner::ObservedV2 => {
                    "cannot be used in an @ObservedV2 class. Use @Trace instead"
                }
                "State" | "Prop" | "Link" | "ObjectLink" | "Provide" | "Consume" | "Watch"
                | "StorageLink" | "StorageProp" | "LocalStorageLink" | "LocalStorageProp"
                    if self.owner != Owner::Component =>
                {
                    if self.owner == Owner::ComponentV2 {
                        "is a V1 decorator and cannot be used in @ComponentV2"
                    } else {
                        "requires a V1 component struct"
                    }
                }
                "Monitor" | "SyncMonitor" | "Computed"
                    if !matches!(self.owner, Owner::ComponentV2 | Owner::ObservedV2) =>
                {
                    "requires @ComponentV2 or @ObservedV2"
                }
                "Computed" if !matches!(member, Member::Method(MethodDefinitionKind::Get)) => {
                    "can only decorate a getter"
                }
                "Monitor" | "SyncMonitor"
                    if !matches!(member, Member::Method(MethodDefinitionKind::Method)) =>
                {
                    "can only decorate a method"
                }
                "Require"
                    if self.owner == Owner::ComponentV2
                        && !has(decorators, "Param")
                        && !has(decorators, "BuilderParam") =>
                {
                    "must be paired with @Param or @BuilderParam in @ComponentV2"
                }
                "Local" | "Param" | "Once" | "Event" | "Provider" | "Consumer" => {
                    if self.owner != Owner::ComponentV2 || !instance_property {
                        "requires an instance property of an @ComponentV2 struct"
                    } else if tag == "Once" {
                        if has(decorators, "Param") {
                            continue;
                        }
                        "must be paired with @Param on the same property"
                    } else if tag == "Param"
                        && matches!(member, Member::Property { initialized: false })
                        && !has(decorators, "Require")
                    {
                        "requires @Require when the property has no default value"
                    } else if let Some(first) = state {
                        self.errors.push((
                            decorator.span,
                            format!(
                                "@{tag} cannot be combined with @{first} on the same property."
                            ),
                        ));
                        continue;
                    } else {
                        state = Some(tag);
                        continue;
                    }
                }
                _ => continue,
            };
            self.errors
                .push((decorator.span, format!("@{tag} {error}.")));
        }
    }

    pub fn diagnostics(self, text: &str) -> Vec<Value> {
        self.errors
            .into_iter()
            .map(|(span, message)| {
                json!({
                    "range": crate::range(text, span), "message":message,
                    "source":"arkui", "code":"ARKUI_STATE_DECORATOR", "severity":1
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use crate::Document;

    #[test]
    fn v2_parameters_and_observation_methods_follow_ets_loader_rules() {
        let doc = Document::parse(
            r#"
@ComponentV2 struct Panel {
  @Param @Once @Require input: string;
  @Param withoutDefault: number;
  @Require @Local invalid: number = 0;
  @Computed get label(): string { return this.input; }
  @Monitor('input') changed() {}
  build() {}
}
@ObservedV2 class Model {
  @Trace count: number = 0;
  @State misplaced: number = 0;
  @Computed invalid(): number { return this.count; }
  @SyncMonitor('count') changed() {}
}
@Component struct Old {
  @Monitor('input') changed() {}
  build() {}
}
"#
            .into(),
        );
        let tags: Vec<_> = doc
            .decorator_diagnostics
            .iter()
            .map(|d| {
                d["message"]
                    .as_str()
                    .unwrap()
                    .split_whitespace()
                    .next()
                    .unwrap()
            })
            .collect();
        assert_eq!(
            tags,
            ["@Param", "@Require", "@State", "@Computed", "@Monitor"]
        );
    }

    #[test]
    fn state_decorators_are_checked_per_owner_and_property() {
        let text = r#"
@Component struct Old {
  /* 🦀 */ @Local value: number = 0;
  @State ok: string = '@Param';
  build() {}
}
@ComponentV2 struct Modern {
  @State value: number = 0;
  @Prop enabled: boolean = true;
  @Once invalid: number = 0;
  @Once @Param initial: number = 1;
  @Local @Event conflict: () => void = () => {};
  @Trace misplaced: number = 0;
  @Event changed: () => void = () => {};
  @Local count: number = 1;
  build() {}
}
@ObservedV2 class Model { @Trace value: number = 1; }
class Plain { @Trace value: number = 1; }
@Observed @ObservedV2 class Mixed {}
"#;
        let doc = Document::parse(text.into());
        let errors = doc.decorator_diagnostics;
        let spans: Vec<_> = errors
            .iter()
            .map(|d| {
                let range = &d["range"];
                &text[crate::offset_at(text, &range["start"]).unwrap()
                    ..crate::offset_at(text, &range["end"]).unwrap()]
            })
            .collect();
        assert_eq!(
            spans,
            [
                "@Local",
                "@State",
                "@Prop",
                "@Once",
                "@Event",
                "@Trace",
                "@Trace",
                "@ObservedV2"
            ]
        );
        assert_eq!(errors[0]["range"]["start"]["character"], 11);
    }
}
