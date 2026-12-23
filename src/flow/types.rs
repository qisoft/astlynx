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

    /// Members of project classes that extend or implement the declared type. The
    /// flag tells that there may be more of them.
    pub(super) fn implementers(
        &mut self,
        unit: &Rc<Unit<'a>>,
        ty: &str,
        name: &str,
        kind: MethodDefinitionKind,
    ) -> Result<(Vec<Rc<Def<'a>>>, bool)> {
        let mut out: Vec<Rc<Def<'a>>> = vec![];
        let all = self.descendants(unit, ty)?;
        let mut more = all.1;
        let setter = kind == MethodDefinitionKind::Set;
        for class in all.0.iter() {
            // It may have the member from a base class. That of the type itself
            // is known to the caller.
            let mut at = class.clone();
            let mut member = own_member(&at, name, false, setter);
            for _ in 0..MAX_DEPTH {
                if member.is_some() {
                    break;
                }
                at = match self.superclass(&at).map(|base| base.val) {
                    Some(Val::Class(base)) if base.name == ty && base.unit.path == unit.path => {
                        break
                    }
                    Some(Val::Class(base)) => base,
                    Some(_) => {
                        more = true;
                        break;
                    }
                    None => break,
                };
                member = own_member(&at, name, false, setter);
            }
            let def = match member {
                Some(Member::Method(def, found)) if found == kind => def,
                // A field of a derived class takes the place of a method.
                Some(Member::Property(owner, p)) if kind == MethodDefinitionKind::Method => {
                    match field(&owner, p) {
                        Some(def) => def,
                        None => {
                            more |= p.value.is_some();
                            continue;
                        }
                    }
                }
                _ => continue,
            };
            if out
                .iter()
                .any(|d| (&d.unit.path, d.at) == (&def.unit.path, def.at))
            {
                continue;
            }
            match def.call.body().is_some() {
                true if out.len() < ALTERNATIVES => out.push(def),
                true => more = true,
                false => {}
            }
        }
        out.sort_by_key(|d| (d.unit.path.clone(), d.at));
        Ok((out, more))
    }

    /// Project classes that extend or implement the declared type, over any
    /// number of steps. The flag tells that there may be more of them.
    pub(super) fn descendants(&mut self, unit: &Rc<Unit<'a>>, ty: &str) -> Result<Descendants<'a>> {
        let own = (unit.path.clone(), ty.to_owned());
        if let Some(known) = self.descendants.get(&own) {
            return Ok(known.clone());
        }
        let mut out = vec![];
        let mut pending = vec![(unit.clone(), ty.to_owned())];
        let mut seen: HashSet<_> = HashSet::from([own.clone()]);
        let mut more = false;
        while let Some((base, ty)) = pending.pop() {
            if ty.is_empty() {
                continue;
            }
            for local in self.spellings(&base, &ty)? {
                let graph = self.units.graph;
                let rows = graph.rows("implementations", &local, None, MAX_HEIRS + 1)?;
                more |= rows.len() > MAX_HEIRS;
                for row in rows.iter().take(MAX_HEIRS) {
                    let Some(unit) = self.units.get(strv(row, "path"))? else {
                        more = true;
                        continue;
                    };
                    let Some(class) = heir(&unit, row) else {
                        continue;
                    };
                    if !self.inherits_from(&unit, class, (&base.path, &ty))? {
                        continue;
                    }
                    let class = self.class_ref(&unit, class);
                    if seen.insert((unit.path.clone(), class.name.clone())) {
                        pending.push((unit.clone(), class.name.clone()));
                        out.push(class);
                    }
                }
            }
        }
        let out = (Rc::new(out), more);
        self.descendants.insert(own, out.clone());
        Ok(out)
    }

    fn inherits_from(
        &mut self,
        unit: &Rc<Unit<'a>>,
        class: &'a Class<'a>,
        (path, ty): (&str, &str),
    ) -> Result<bool> {
        let mut parents = vec![];
        match class.super_class.as_ref().map(|e| e.get_inner_expression()) {
            Some(Expression::Identifier(id)) => parents.push((&**id, None)),
            Some(Expression::StaticMemberExpression(m)) => {
                if let Expression::Identifier(id) = &m.object {
                    parents.push((id, Some(m.property.name.as_str())));
                }
            }
            _ => {}
        }
        for item in &class.implements {
            match &item.expression {
                TSTypeName::IdentifierReference(id) => parents.push((id, None)),
                TSTypeName::QualifiedName(q) => {
                    if let TSTypeName::IdentifierReference(id) = &q.left {
                        parents.push((id, Some(q.right.name.as_str())));
                    }
                }
                TSTypeName::ThisExpression(_) => {}
            }
        }
        for (id, part) in parents {
            let Some(symbol) = unit.symbol(id) else {
                continue;
            };
            let mut found = Some(self.follow_symbol(unit, symbol)?);
            if let Some(part) = part {
                found = match found {
                    Some(Found::Namespace(module)) => self.exported(&module, part, 0)?,
                    _ => None,
                };
            }
            if let Some(Found::Symbol(u, id)) = found {
                if u.path == path && u.sem.scoping().symbol_name(id) == ty {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Names that files give the declaration, its own one first. The index only
    /// knows the text of a heritage clause.
    fn spellings(&mut self, unit: &Rc<Unit<'a>>, ty: &str) -> Result<Vec<String>> {
        if self.renamed.is_none() {
            let mut renamed: HashMap<String, BTreeSet<String>> = HashMap::new();
            for (kind, whole) in [
                ("alias", false),
                ("export_alias", true),
                ("default_import", false),
            ] {
                self.units
                    .graph
                    .visit_rows(kind, "", None, None, None, |row| {
                        let (name, detail) = (strv(&row, "name"), strv(&row, "detail"));
                        let (from, to) = match (kind, whole) {
                            (_, true) => (name.to_owned(), detail),
                            // Only the last part of a specifier names the file.
                            ("default_import", _) => (format!("./{}", stem(detail)), name),
                            _ => (detail.to_owned(), name),
                        };
                        renamed.entry(from).or_default().insert(to.to_owned());
                        Ok(true)
                    })?;
            }
            self.renamed = Some(renamed);
        }
        let mut out = vec![ty.to_owned()];
        let symbol = unit.sem.scoping().get_root_binding(ty);
        if let Some(Found::Symbol(u, id)) = self.exported(&unit.path, "default", 0)? {
            if u.path == unit.path && Some(id) == symbol {
                out.extend(["default".to_owned(), format!("./{}", stem(&unit.path))]);
            }
        }
        let renamed = self.renamed.as_ref().unwrap();
        let mut at = 0;
        while let Some(name) = out.get(at).filter(|_| out.len() < MAX_HEIRS) {
            let more = renamed.get(name).into_iter().flatten().cloned();
            let more: Vec<_> = more.filter(|name| !out.contains(name)).collect();
            out.extend(more);
            at += 1;
        }
        out.retain(|name| !name.starts_with("./") && name != "default");
        Ok(out)
    }
}

/// Classes with one name in a heritage clause that are looked at.
const MAX_HEIRS: usize = 32;

/// Classes and whether there may be more of them.
pub(super) type Descendants<'a> = (Rc<Vec<Rc<ClassRef<'a>>>>, bool);

/// The class whose head is at the position of this row.
fn heir<'a>(unit: &Rc<Unit<'a>>, row: &Value) -> Option<&'a Class<'a>> {
    let number = |key: &str| row[key].as_u64().unwrap_or(1) as usize;
    let at = unit.offset(number("line"), number("column")).unwrap_or(0);
    let classes = unit.sem.nodes().iter().filter_map(|n| match n.kind() {
        AstKind::Class(c) if c.span.start <= at && at < c.body.span.start => Some(c),
        _ => None,
    });
    classes.last()
}

/// The name of a file as an import without an extension spells it.
fn stem(path: &str) -> &str {
    let mut parts = path.trim_matches(['\'', '"']).rsplit('/');
    let bare = |part: &str| part.split('.').next().map(str::len);
    let last = parts.next().unwrap_or_default();
    let last = &last[..bare(last).unwrap_or(0)];
    match (last, parts.next()) {
        ("index", Some(directory)) => directory,
        _ => last,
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

/// The declared type has no objects.
pub(super) fn plain(annotation: Option<&TSTypeAnnotation>) -> bool {
    fn all(ty: &TSType) -> bool {
        match ty {
            TSType::TSStringKeyword(_)
            | TSType::TSNumberKeyword(_)
            | TSType::TSBooleanKeyword(_)
            | TSType::TSBigIntKeyword(_)
            | TSType::TSSymbolKeyword(_)
            | TSType::TSNullKeyword(_)
            | TSType::TSUndefinedKeyword(_)
            | TSType::TSLiteralType(_)
            | TSType::TSTemplateLiteralType(_) => true,
            TSType::TSTypeOperatorType(t) => {
                t.operator == TSTypeOperatorOperator::Unique && all(&t.type_annotation)
            }
            TSType::TSParenthesizedType(t) => all(&t.type_annotation),
            TSType::TSUnionType(t) => t.types.iter().all(all),
            _ => false,
        }
    }
    annotation.is_some_and(|a| all(&a.type_annotation))
}
