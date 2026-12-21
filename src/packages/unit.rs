//! Path-independent module facts. Never persist a resolved path or an AST.
use super::*;
use serde::{Deserialize, Serialize};
use tree_sitter::Node;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Unit {
    pub definitions: BTreeMap<String, Definition>,
    pub imports: BTreeMap<String, (String, String)>,
    pub exports: BTreeMap<String, (String, String)>,
    pub stars: Vec<String>,
    pub partial: bool,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Definition {
    pub line: usize,
    pub column: usize,
    pub sites: Vec<Site>,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Site {
    pub line: usize,
    pub column: usize,
    pub kind: String,
    pub expr: String,
}

fn text<'a>(node: Node, s: &'a str) -> &'a str {
    &s[node.byte_range()]
}
fn source(node: Node, s: &str) -> String {
    node.child_by_field_name("source")
        .map(|v| text(v, s).trim_matches(['\'', '"']).to_owned())
        .unwrap_or_default()
}
fn binding(node: Node, s: &str) -> Option<(String, String)> {
    let name = node.child_by_field_name("name")?;
    let alias = node.child_by_field_name("alias").unwrap_or(name);
    Some((text(name, s).into(), text(alias, s).into()))
}
impl Unit {
    pub fn parse(module: &languages::Language, s: &str) -> Result<Self> {
        let tree = module.tree(s)?;
        let root = tree.root_node();
        let mut unit = Self {
            partial: root.has_error(),
            ..Self::default()
        };
        let mut facts = parser::extract(root, s, module, "<module>")?;
        let mut owners = BTreeMap::new();
        for f in &facts {
            if f.kind == "definitions" && f.owner == "<module>" {
                let key = format!("{}@{}:{}", f.name, f.line, f.col);
                owners.insert(key, f.name.clone());
                unit.definitions.insert(
                    f.name.clone(),
                    Definition {
                        line: f.line,
                        column: f.col,
                        sites: vec![],
                    },
                );
            }
        }
        let mut cursor = root.walk();
        for n in root.named_children(&mut cursor) {
            match n.kind() {
                "import_statement" => unit.imports(n, s),
                "export_statement" => {
                    unit.exports(n, s);
                    if n.child(1).is_some_and(|t| t.kind() == "default") {
                        if let Some(value) = n.child_by_field_name("value") {
                            unit.assign("default", value, s, module, &mut owners, &mut facts);
                        }
                    }
                }
                "expression_statement" => unit.commonjs(n, s, module, &mut owners, &mut facts),
                _ => {}
            }
        }
        for f in facts {
            if !matches!(
                f.kind,
                "calls"
                    | "effect"
                    | "model"
                    | "coverage"
                    | "diagnostics"
                    | "parameter_call"
                    | "boundary"
            ) {
                continue;
            }
            if let Some(def) = owners
                .get(&f.owner)
                .and_then(|k| unit.definitions.get_mut(k))
            {
                def.sites.push(Site {
                    line: f.line,
                    column: f.col,
                    kind: if matches!(f.kind, "parameter_call" | "boundary") {
                        "dispatch".into()
                    } else if f.kind == "calls" {
                        String::new()
                    } else {
                        f.name
                    },
                    expr: f.detail,
                });
            }
        }
        Ok(unit)
    }

    fn imports(&mut self, n: Node, s: &str) {
        let from = source(n, s);
        let mut cursor = n.walk();
        for clause in n
            .named_children(&mut cursor)
            .filter(|c| c.kind() == "import_clause")
        {
            let mut children = clause.walk();
            for child in clause.named_children(&mut children) {
                if child.kind() == "identifier" {
                    self.imports
                        .insert(text(child, s).into(), (from.clone(), "default".into()));
                } else if child.kind() == "named_imports" {
                    let mut items = child.walk();
                    for item in child.named_children(&mut items) {
                        if let Some((name, local)) = binding(item, s) {
                            self.imports.insert(local, (from.clone(), name));
                        }
                    }
                }
            }
        }
    }

    fn exports(&mut self, n: Node, s: &str) {
        let from = source(n, s);
        let default = n.child(1).is_some_and(|t| t.kind() == "default");
        if n.child(1).is_some_and(|t| t.kind() == "*") {
            self.stars.push(from.clone())
        }
        let mut cursor = n.walk();
        for child in n.named_children(&mut cursor) {
            if child.kind() == "export_clause" {
                let mut items = child.walk();
                for item in child.named_children(&mut items) {
                    if let Some((name, alias)) = binding(item, s) {
                        self.exports.insert(alias, (from.clone(), name));
                    }
                }
            } else if child.kind() == "lexical_declaration"
                || child.kind() == "variable_declaration"
            {
                let mut vars = child.walk();
                for v in child.named_children(&mut vars) {
                    if let Some(id) = v.child_by_field_name("name") {
                        let name = text(id, s);
                        self.exports
                            .insert(name.into(), (String::new(), name.into()));
                    }
                }
            } else if let Some(id) = child
                .child_by_field_name("name")
                .or_else(|| (child.kind() == "identifier").then_some(child))
            {
                let name = text(id, s);
                self.exports.insert(
                    if default { "default" } else { name }.into(),
                    (String::new(), name.into()),
                );
            }
        }
    }

    fn commonjs(
        &mut self,
        n: Node,
        s: &str,
        m: &languages::Language,
        owners: &mut BTreeMap<String, String>,
        facts: &mut Vec<parser::Fact>,
    ) {
        let Some(assign) = n
            .named_child(0)
            .filter(|c| c.kind() == "assignment_expression")
        else {
            return;
        };
        let (Some(left), Some(right)) = (
            assign.child_by_field_name("left"),
            assign.child_by_field_name("right"),
        ) else {
            return;
        };
        let lhs = text(left, s);
        let name = if lhs == "module.exports" {
            "default"
        } else if let Some(name) = lhs
            .strip_prefix("module.exports.")
            .or_else(|| lhs.strip_prefix("exports."))
        {
            name
        } else {
            return;
        };
        if lhs == "module.exports" && right.kind() == "object" {
            let mut cursor = right.walk();
            for item in right.named_children(&mut cursor) {
                if item.kind() == "shorthand_property_identifier" {
                    let key = text(item, s);
                    self.exports.insert(key.into(), (String::new(), key.into()));
                } else if let (Some(key), Some(value)) = (
                    item.child_by_field_name("key"),
                    item.child_by_field_name("value"),
                ) {
                    self.assign(text(key, s), value, s, m, owners, facts);
                }
            }
        } else {
            self.assign(name, right, s, m, owners, facts);
        }
    }

    fn assign(
        &mut self,
        name: &str,
        right: Node,
        s: &str,
        m: &languages::Language,
        owners: &mut BTreeMap<String, String>,
        facts: &mut Vec<parser::Fact>,
    ) {
        if right.kind() == "identifier" {
            self.exports
                .insert(name.into(), (String::new(), text(right, s).into()));
        } else if matches!(right.kind(), "arrow_function" | "function_expression") {
            let pos = right.start_position();
            let owner = format!("export@{}", right.start_byte());
            owners.insert(owner.clone(), name.into());
            self.definitions.insert(
                name.into(),
                Definition {
                    line: pos.row + 1,
                    column: pos.column + 1,
                    sites: vec![],
                },
            );
            self.exports
                .insert(name.into(), (String::new(), name.into()));
            match parser::extract(right, s, m, &owner) {
                Ok(extra) => facts.extend(extra),
                Err(_) => self.partial = true,
            }
        }
    }
}
