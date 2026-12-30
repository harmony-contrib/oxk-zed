//! Keep tsrs's selected overload, links and comment text. Compact its SDK tag
//! paragraphs into a single Markdown list for both hover and completion.
use serde_json::Value;

pub fn render(contents: &mut Value) {
    if contents["kind"] != "markdown" {
        return;
    }
    let Some(Value::String(text)) = contents.get_mut("value") else {
        return;
    };
    if !text.contains("*@") {
        return;
    }
    let mut output = String::with_capacity(text.len());
    let mut previous_tag = false;
    let mut fenced = false;
    for (index, paragraph) in text.split("\n\n").enumerate() {
        let tag = paragraph
            .strip_prefix("*@")
            .and_then(|s| s.split_once('*'))
            .filter(|(name, _)| {
                !fenced
                    && matches!(
                        *name,
                        "syscap"
                            | "sysCap"
                            | "since"
                            | "deprecated"
                            | "useinstead"
                            | "permission"
                            | "atomicservice"
                            | "crossplatform"
                            | "famodelonly"
                            | "FAModelOnly"
                            | "stagemodelonly"
                            | "StageModelOnly"
                    )
            });
        if index != 0 {
            output.push_str(if tag.is_some() && previous_tag {
                "\n"
            } else {
                "\n\n"
            });
        }
        previous_tag = tag.is_some();
        if let Some((name, body)) = tag {
            output.push_str(&format!("- **@{name}**{body}"));
        } else {
            output.push_str(paragraph);
        }
        for line in paragraph.lines() {
            if line.starts_with("```") {
                fenced = !fenced;
            }
        }
    }
    *text = output;
}
