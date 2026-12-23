//! Bounded lexical evidence for JavaScript and TypeScript. Never execute source.
use super::*;

fn function(n: Node) -> bool {
    matches!(
        n.kind(),
        "function_declaration"
            | "method_definition"
            | "arrow_function"
            | "function_expression"
            | "generator_function"
            | "generator_function_declaration"
    )
}

fn ancestors(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    std::iter::successors(n.parent(), |p| p.parent()).take(256)
}

#[derive(Clone, Copy)]
enum Binding {
    Local,
    Parameter { default_import: bool, array: bool },
}

#[derive(Default)]
pub(super) struct Bindings {
    lexical: HashMap<usize, HashMap<String, Binding>>,
    factories: HashMap<usize, String>,
    // A modeled member stored in a local is a candidate only if later called.
    aliases: HashMap<(usize, String), Alias>,
}

struct Alias {
    model: String,
    expression: String,
    condition: Option<serde_json::Value>,
}

impl Bindings {
    pub fn record(&mut self, n: Node, s: &str) {
        if function(n) {
            let map = self.lexical.entry(n.id()).or_default();
            if let Some(id) = n.child_by_field_name("parameter") {
                map.insert(
                    raw(id, s).into(),
                    Binding::Parameter {
                        default_import: false,
                        array: false,
                    },
                );
            }
            if let Some(args) = n.child_by_field_name("parameters") {
                for arg in args.named_children(&mut args.walk()) {
                    let id = arg
                        .child_by_field_name("pattern")
                        .or_else(|| arg.child_by_field_name("left"))
                        .unwrap_or(arg);
                    if id.kind() != "identifier" {
                        continue;
                    }
                    let default_import = arg
                        .child_by_field_name("value")
                        .or_else(|| arg.child_by_field_name("right"))
                        .is_some_and(|x| x.kind() == "identifier");
                    let array = arg
                        .child_by_field_name("type")
                        .and_then(|x| x.named_child(0))
                        .is_some_and(|ty| {
                            ty.kind() == "array_type"
                                || (ty.kind() == "generic_type" && raw(ty, s).starts_with("Array<"))
                        });
                    map.insert(
                        raw(id, s).into(),
                        Binding::Parameter {
                            default_import,
                            array,
                        },
                    );
                }
            }
        } else if matches!(n.kind(), "statement_block" | "program" | "switch_body") {
            // A function is visible in its whole block, also above its line.
            let mut cursor = n.walk();
            for item in n.named_children(&mut cursor) {
                let item = item.child_by_field_name("declaration").unwrap_or(item);
                if matches!(
                    item.kind(),
                    "function_declaration" | "generator_function_declaration" | "class_declaration"
                ) {
                    if let Some(id) = item.child_by_field_name("name") {
                        self.lexical
                            .entry(n.id())
                            .or_default()
                            .insert(raw(id, s).into(), Binding::Local);
                    }
                }
            }
        } else if n.kind() == "variable_declarator" {
            let Some(name) = n
                .child_by_field_name("name")
                .filter(|x| x.kind() == "identifier")
            else {
                return;
            };
            if let Some(block) = ancestors(n).find(|p| {
                matches!(
                    p.kind(),
                    "statement_block" | "program" | "for_statement" | "for_in_statement"
                )
            }) {
                self.lexical
                    .entry(block.id())
                    .or_default()
                    .insert(raw(name, s).into(), Binding::Local);
            }
        }
    }

    fn lookup(&self, n: Node, name: &str) -> Option<(Binding, &'static str)> {
        let mut crossed = false;
        for parent in ancestors(n) {
            if let Some(binding) = self.lexical.get(&parent.id()).and_then(|m| m.get(name)) {
                let scope = if parent.kind() == "program" {
                    "module"
                } else if crossed {
                    "captured"
                } else if matches!(binding, Binding::Parameter { .. }) {
                    "argument"
                } else {
                    "local"
                };
                return Some((*binding, scope));
            }
            crossed |= function(parent);
        }
        None
    }

    fn local_key(&self, n: Node, name: &str) -> Option<(usize, String)> {
        for parent in ancestors(n) {
            if let Some(binding) = self.lexical.get(&parent.id()).and_then(|b| b.get(name)) {
                return matches!(binding, Binding::Local).then(|| (parent.id(), name.into()));
            }
            if function(parent) {
                break;
            }
        }
        None
    }

    pub fn callback(&self, n: Node, name: &str) -> bool {
        matches!(
            self.lookup(n, name),
            Some((
                Binding::Parameter {
                    default_import: false,
                    ..
                },
                _
            ))
        )
    }

    pub fn describe(
        &mut self,
        n: Node,
        s: &str,
        owner: &str,
        effects: &crate::languages::Effects,
        out: &mut Vec<Fact>,
    ) {
        let field = |k| n.child_by_field_name(k);
        let mut meta = serde_json::Map::new();
        let mut site = n;
        let target = match n.kind() {
            "assignment_expression" | "augmented_assignment_expression" => field("left"),
            "update_expression" => field("argument"),
            "unary_expression" if field("operator").is_some_and(|o| o.kind() == "delete") => {
                field("argument")
            }
            "call_expression" | "new_expression" => {
                let Some(f) = field("function").or_else(|| field("constructor")) else {
                    return;
                };
                site = f;
                if !self.aliases.is_empty() && f.kind() == "identifier" {
                    if let Some(alias) = self
                        .local_key(n, raw(f, s))
                        .and_then(|key| self.aliases.get(&key))
                    {
                        out.push(fact("model", &alias.model, f, &alias.expression, owner));
                        if let Some(condition) = &alias.condition {
                            meta.insert("condition".into(), condition.clone());
                        }
                    }
                }
                if let (Some(obj), Some(prop)) = (
                    f.child_by_field_name("object"),
                    f.child_by_field_name("property"),
                ) {
                    if matches!(
                        raw(prop, s),
                        "splice"
                            | "push"
                            | "pop"
                            | "shift"
                            | "unshift"
                            | "reverse"
                            | "sort"
                            | "fill"
                            | "copyWithin"
                    ) && matches!(
                        self.lookup(n, raw(obj, s)),
                        Some((Binding::Parameter { array: true, .. }, _))
                    ) {
                        meta.insert("array_mutator".into(), true.into());
                        Some(obj)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            "public_field_definition" | "field_definition" => {
                if let Some(id) = field("name").or_else(|| field("property")) {
                    out.push(fact("field", raw(id, s), id, raw(n, s), owner));
                }
                return;
            }
            "variable_declarator" => {
                if let (Some(name), Some(v)) = (
                    field("name"),
                    field("value").filter(|x| x.kind() == "member_expression"),
                ) {
                    if let (Some(key), Some(model)) = (
                        self.local_key(n, raw(name, s)),
                        effects.models.get(raw(v, s)),
                    ) {
                        self.aliases.insert(
                            key,
                            Alias {
                                model: model.clone(),
                                expression: raw(v, s).into(),
                                condition: None,
                            },
                        );
                    }
                }
                // A factory result is not the factory body. Preserve an unknown
                // boundary and report possible entropy in returned implementations.
                if let (Some(name), Some(v)) = (
                    field("name"),
                    field("value").filter(|x| x.kind() == "call_expression"),
                ) {
                    let Some(callee) = v.child_by_field_name("function") else {
                        return;
                    };
                    let mut inner = callee;
                    while inner.kind() == "parenthesized_expression" {
                        let Some(child) = inner.named_child(0) else {
                            return;
                        };
                        inner = child;
                    }
                    if function(inner) {
                        let key = owner_key(raw(name, s), name);
                        out.push(fact(
                            "boundary",
                            "factory",
                            name,
                            "callable returned by factory",
                            &key,
                        ));
                        self.factories.insert(inner.id(), key);
                    }
                }
                return;
            }
            "member_expression" if !self.factories.is_empty() => {
                // A reference alone (including a feature test) is not a call.
                let Some(kind) = effects.models.get(raw(n, s)) else {
                    return;
                };
                let invoked = n.parent().is_some_and(|p| {
                    p.kind() == "call_expression" && p.child_by_field_name("function") == Some(n)
                });
                let bound = n.parent().is_some_and(|p| {
                    p.child_by_field_name("property")
                        .is_some_and(|id| raw(id, s) == "bind")
                });
                if invoked || bound {
                    let mut returned = false;
                    for p in ancestors(n) {
                        if let Some(key) = self.factories.get(&p.id()) {
                            if returned {
                                out.push(fact("model", kind, n, raw(n, s), key));
                            }
                            break;
                        }
                        returned |= p.kind() == "return_statement";
                    }
                }
                return;
            }
            "throw_statement" => None,
            _ => return,
        };
        if let Some(t) = target {
            let mut base = t;
            while let Some(obj) = base.child_by_field_name("object") {
                base = obj
            }
            let scope = if base.kind() == "this" {
                "receiver"
            } else if let Some((_, binding)) = self.lookup(n, raw(base, s)) {
                match binding {
                    "local" if t != base => "alias",
                    "argument" if t == base && !meta.contains_key("array_mutator") => "local",
                    other => other,
                }
            } else {
                "unknown"
            };
            meta.insert("scope".into(), scope.into());
            meta.insert(
                "target".into(),
                raw(t, s).chars().take(80).collect::<String>().into(),
            );
        }
        let mut child = n;
        for parent in ancestors(n) {
            if function(parent) {
                if matches!(parent.kind(), "arrow_function" | "function_expression") {
                    match parent.parent().map(|p| p.kind()) {
                        Some("return_statement" | "arrow_function") => {
                            meta.insert("timing".into(), "returned_callback".into());
                        }
                        Some("arguments") => {
                            meta.insert("timing".into(), "callback".into());
                        }
                        _ => {}
                    }
                }
                break;
            }
            if !meta.contains_key("condition") {
                let condition = match parent.kind() {
                    "required_parameter" | "optional_parameter" | "assignment_pattern" => parent
                        .child_by_field_name("pattern")
                        .or_else(|| parent.child_by_field_name("left"))
                        .map(|id| format!("{} === undefined", raw(id, s))),
                    "if_statement" | "ternary_expression" => parent
                        .child_by_field_name("condition")
                        .filter(|c| *c != child)
                        .map(|c| {
                            if parent.child_by_field_name("alternative") == Some(child) {
                                format!("!({})", raw(c, s))
                            } else {
                                raw(c, s).into()
                            }
                        }),
                    _ => None,
                };
                if let Some(condition) = condition.filter(|c| c.len() <= 100) {
                    meta.insert("condition".into(), condition.into());
                }
            }
            child = parent;
        }
        if n.kind() == "assignment_expression" {
            if let (Some(id), Some(value)) = (
                field("left").filter(|l| l.kind() == "identifier"),
                field("right"),
            ) {
                if let Some(key) = self.local_key(n, raw(id, s)) {
                    if let Some(model) = effects.models.get(raw(value, s)) {
                        self.aliases.insert(
                            key,
                            Alias {
                                model: model.clone(),
                                expression: raw(value, s).into(),
                                condition: meta.get("condition").cloned(),
                            },
                        );
                    } else if !meta.contains_key("condition") {
                        self.aliases.remove(&key);
                    }
                }
            }
        }
        if !meta.is_empty() {
            let mut f = fact("behavior", "", site, "", owner);
            f.detail = serde_json::Value::Object(meta).to_string();
            out.push(f);
        }
    }
}
