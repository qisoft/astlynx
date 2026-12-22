//! What a declared type says about a value.
use super::{members::*, resolve::Found, *};

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn interface_member(
        &mut self,
        unit: &Rc<Unit<'a>>,
        ty: &str,
        name: &str,
    ) -> Option<Kind<'a>> {
        let id = unit.sem.scoping().get_root_binding(ty)?;
        let AstKind::TSInterfaceDeclaration(decl) = unit.declaration(id).1 else {
            return None;
        };
        for s in &decl.body.body {
            if let TSSignature::TSPropertySignature(p) = s {
                if unit.key(&p.key) == name && !p.optional {
                    return Some(
                        self.type_kind(unit, &p.type_annotation.as_ref()?.type_annotation),
                    );
                }
            }
        }
        None
    }

    /// Functions that a computed key can select.
    pub(super) fn choices(&mut self, object: &Arg<'a>, shape: &Rc<Shape<'a>>) -> Arg<'a> {
        let mut found: Vec<_> = shape
            .entries()
            .into_iter()
            .filter_map(|(k, a)| match &a.val {
                Val::Func(c) => Some((k, c.clone())),
                _ => None,
            })
            .collect();
        found.sort_by_key(|(_, c)| (c.def.unit.path.clone(), c.def.at));
        let mut out = object.part("[]");
        if !found.is_empty() {
            out.exact = false;
            out.val = Val::Any(Rc::new(Choice {
                functions: found.into_iter().map(|(_, c)| c).collect(),
                globals: vec![],
                open: shape.is_open(),
            }));
        }
        out
    }

    pub(super) fn type_kind(&mut self, unit: &Rc<Unit<'a>>, ty: &'a TSType<'a>) -> Kind<'a> {
        self.typed(unit, ty, 0)
    }

    fn typed(&mut self, unit: &Rc<Unit<'a>>, ty: &'a TSType<'a>, depth: usize) -> Kind<'a> {
        if depth > 5 {
            return Kind::Unknown;
        }
        match ty {
            TSType::TSArrayType(_) | TSType::TSTupleType(_) => Kind::Array(self.items()),
            TSType::TSStringKeyword(_)
            | TSType::TSNumberKeyword(_)
            | TSType::TSBooleanKeyword(_)
            | TSType::TSBigIntKeyword(_)
            | TSType::TSSymbolKeyword(_)
            | TSType::TSLiteralType(_)
            | TSType::TSTemplateLiteralType(_) => Kind::Builtin,
            TSType::TSTypeOperatorType(t) => self.typed(unit, &t.type_annotation, depth + 1),
            TSType::TSParenthesizedType(t) => self.typed(unit, &t.type_annotation, depth + 1),
            TSType::TSUnionType(u) => {
                let mut kinds = u
                    .types
                    .iter()
                    .filter(|t| {
                        !matches!(t, TSType::TSUndefinedKeyword(_) | TSType::TSNullKeyword(_))
                    })
                    .map(|t| self.typed(unit, t, depth + 1))
                    .collect::<Vec<_>>();
                if kinds.len() == 1 || kinds.iter().all(|k| matches!(k, Kind::Builtin)) {
                    kinds.pop().unwrap_or(Kind::Unknown)
                } else {
                    Kind::Unknown
                }
            }
            TSType::TSIntersectionType(u) => u
                .types
                .iter()
                .map(|t| self.typed(unit, t, depth + 1))
                .find(|k| !matches!(k, Kind::Unknown))
                .unwrap_or(Kind::Unknown),
            TSType::TSTypeReference(r) => {
                let inner = r.type_arguments.as_ref().and_then(|a| a.params.first());
                let TSTypeName::IdentifierReference(id) = &r.type_name else {
                    return Kind::Unknown;
                };
                let Some(symbol) = unit.symbol(id) else {
                    return match id.name.as_str() {
                        "Array" | "ReadonlyArray" => Kind::Array(self.items()),
                        "Map" | "WeakMap" | "ReadonlyMap" => Kind::Map(self.items()),
                        "Set" | "WeakSet" | "ReadonlySet" => Kind::Set(self.items()),
                        "Promise" | "PromiseLike" => {
                            let kind =
                                inner.map_or(Kind::Unknown, |t| self.typed(unit, t, depth + 1));
                            let value = match kind {
                                Kind::Unknown => Arg::unknown(),
                                kind => Arg {
                                    exact: false,
                                    ..Arg::object(kind, String::new(), Home::Local)
                                },
                            };
                            Kind::Promise(Rc::new(value), Fate::Open)
                        }
                        "Readonly" | "NonNullable" | "Required" | "Partial" | "Awaited" => {
                            inner.map_or(Kind::Unknown, |t| self.typed(unit, t, depth + 1))
                        }
                        "Date" | "RegExp" | "Error" | "URL" | "URLSearchParams" | "String"
                        | "Number" | "Uint8Array" | "ArrayBuffer" => Kind::Builtin,
                        _ => Kind::Unknown,
                    };
                };
                let found = self.follow_symbol(unit, symbol);
                match self.settle(Some(found)) {
                    Some(Found::Symbol(unit, id)) => match unit.declaration(id).1 {
                        AstKind::Class(c) => Kind::Instance(self.class_ref(&unit, c), true, None),
                        AstKind::TSInterfaceDeclaration(d) => {
                            Kind::Interface(unit.clone(), d.id.name.to_string())
                        }
                        AstKind::TSTypeAliasDeclaration(d) => {
                            self.typed(&unit, &d.type_annotation, depth + 1)
                        }
                        AstKind::TSEnumDeclaration(_) => Kind::Builtin,
                        _ => Kind::Unknown,
                    },
                    Some(Found::External(module, name)) => Kind::External(module, name),
                    _ => Kind::Unknown,
                }
            }
            _ => Kind::Unknown,
        }
    }

    /// Methods of project classes that extend or implement the declared type.
    pub(super) fn implementers(
        &mut self,
        unit: &Rc<Unit<'a>>,
        ty: &str,
        name: &str,
        kind: MethodDefinitionKind,
    ) -> Result<(Vec<Rc<Def<'a>>>, bool)> {
        let mut out: Vec<Rc<Def<'a>>> = vec![];
        let mut pending = vec![(unit.path.clone(), ty.to_owned())];
        let mut seen: HashSet<_> = pending.iter().cloned().collect();
        let mut more = false;
        while let Some((path, ty)) = pending.pop() {
            if ty.is_empty() {
                continue;
            }
            let rows = self.units.graph.rows("implementations", &ty, None, 33)?;
            more |= rows.len() > 32;
            for row in rows.iter().take(32) {
                let Some(unit) = self.units.get(strv(row, "path"))? else {
                    more = true;
                    continue;
                };
                let at = unit
                    .offset(
                        row["line"].as_u64().unwrap_or(1) as usize,
                        row["column"].as_u64().unwrap_or(1) as usize,
                    )
                    .unwrap_or(0);
                let class = unit
                    .sem
                    .nodes()
                    .iter()
                    .filter_map(|n| match n.kind() {
                        AstKind::Class(c) if c.span.start <= at && at < c.body.span.start => {
                            Some(c)
                        }
                        _ => None,
                    })
                    .last();
                let Some(class) = class else { continue };
                let mut parents = vec![];
                if let Some(Expression::Identifier(id)) = &class.super_class {
                    parents.push(id);
                }
                for item in &class.implements {
                    if let TSTypeName::IdentifierReference(id) = &item.expression {
                        parents.push(id);
                    }
                }
                let mut matches = false;
                for id in parents {
                    let Some(symbol) = unit.symbol(id) else {
                        continue;
                    };
                    if let Found::Symbol(u, id) = self.follow_symbol(&unit, symbol)? {
                        matches |= u.path == path && u.sem.scoping().symbol_name(id) == ty;
                    }
                }
                if !matches {
                    continue;
                }
                let class = self.class_ref(&unit, class);
                if seen.insert((unit.path.clone(), class.name.clone())) {
                    pending.push((unit.path.clone(), class.name.clone()));
                }
                let setter = kind == MethodDefinitionKind::Set;
                if let Some(Member::Method(def, found)) = own_member(&class, name, false, setter) {
                    if found == kind && def.call.body().is_some() {
                        if out.len() < 6 {
                            out.push(def);
                        } else {
                            more = true;
                        }
                    }
                }
            }
        }
        out.sort_by_key(|d| (d.unit.path.clone(), d.at));
        Ok((out, more))
    }
}

/// The type rules out null and undefined.
pub(super) fn definite(t: &TSType) -> bool {
    match t {
        TSType::TSAnyKeyword(_)
        | TSType::TSUnknownKeyword(_)
        | TSType::TSUndefinedKeyword(_)
        | TSType::TSNullKeyword(_)
        | TSType::TSVoidKeyword(_) => false,
        TSType::TSUnionType(u) => u.types.iter().all(definite),
        TSType::TSParenthesizedType(p) => definite(&p.type_annotation),
        _ => true,
    }
}
