//! Lexical JS/TS this evidence. Keep the actual caller (including a named
//! arrow) independent of the method that supplied its receiver.
use super::*;

type Methods = HashMap<(bool, String), Option<String>>;

#[derive(Default)]
pub(super) struct Classes(HashMap<usize, Methods>);

fn is_static(method: Node) -> bool {
    method
        .children(&mut method.walk())
        .any(|n| n.kind() == "static")
}

fn methods(body: Node, source: &str) -> Methods {
    let mut methods = Methods::new();
    let mut dynamic = [false; 2];
    for member in body.named_children(&mut body.walk()) {
        // JS fields use "property" where TypeScript uses "name".
        let Some(id) = member
            .child_by_field_name("name")
            .or_else(|| member.child_by_field_name("property"))
        else {
            continue;
        };
        let mut key = id;
        if id.kind() == "computed_property_name" {
            let Some(literal) = id
                .named_child(0)
                .filter(|n| n.kind() == "string" && id.named_child_count() == 1)
            else {
                dynamic[is_static(member) as usize] = true;
                continue;
            };
            key = literal;
        }
        let name = raw(key, source);
        if name.contains('\\') {
            dynamic[is_static(member) as usize] = true;
            continue;
        }
        // Quoted keys shadow plain identifiers even though the graph does
        // not name their definitions as plain identifiers.
        let name = if key.kind() == "string" {
            name.trim_matches(['\'', '"'])
        } else {
            name
        };
        let target = (member.kind() == "method_definition" && id == key && key.kind() != "string")
            .then(|| owner_key(name, id));
        // A field or a second declaration with this name makes the target ambiguous.
        methods
            .entry((is_static(member), name.to_owned()))
            .and_modify(|v| *v = None)
            .or_insert(target);
    }
    methods.retain(|(is_static, _), _| !dynamic[*is_static as usize]);
    methods
}

impl Classes {
    pub(super) fn target(&mut self, call: Node, source: &str) -> Option<&str> {
        let expr = call.child_by_field_name("function")?;
        if expr.kind() != "member_expression"
            || expr.child_by_field_name("object")?.kind() != "this"
        {
            return None;
        }
        let name = raw(expr.child_by_field_name("property")?, source);
        let mut node = call;
        while let Some(parent) = node.parent() {
            match parent.kind() {
                "method_definition" => {
                    let body = parent.parent()?;
                    let params = parent.child_by_field_name("parameters")?;
                    if body.kind() != "class_body"
                        || (params != node && parent.child_by_field_name("body")? != node)
                    {
                        return None;
                    }
                    // A TS method can explicitly declare a different this type.
                    if params.named_children(&mut params.walk()).any(|p| {
                        p.child_by_field_name("pattern")
                            .is_some_and(|id| id.kind() == "this")
                    }) {
                        return None;
                    }
                    return self
                        .0
                        .entry(body.id())
                        .or_insert_with(|| methods(body, source))
                        .get(&(is_static(parent), name.to_owned()))?
                        .as_deref();
                }
                "function_declaration"
                | "function_expression"
                | "generator_function"
                | "generator_function_declaration"
                | "class_body" => return None,
                // Arrow functions inherit their enclosing receiver.
                _ => node = parent,
            }
        }
        None
    }
}
