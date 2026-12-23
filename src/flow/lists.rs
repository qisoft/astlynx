//! What methods of lists do with their items and callbacks, and how the platform
//! builds a list.
use super::{builtin::Method, calls::Call, walk::Use, *};

/// Objects in the result of one callback that are kept apart by round.
const OBJECTS: usize = 256;

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn builtin(
        &mut self,
        call: &Call<'a>,
        method: Method,
        kind: &str,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let recv = call.recv.clone().unwrap_or_else(Arg::unknown);
        let map = matches!(recv.val, Val::Object(Kind::Map(_)));
        let (item, key) = match map {
            true => self.entry(&recv),
            false => (self.element(&recv, None), Arg::unknown()),
        };
        let reduces = matches!(call.name.as_str(), "reduce" | "reduceRight");
        if reduces && call.args.len() == 1 && !matches!(call.args[0].val, Val::Rest) {
            // Without a start value an empty list is an error.
            if self.visited(&recv, &call.name).1 == 0 {
                let link = call.link.clone();
                let reason = "reduce of an empty list without a start value";
                self.emit(cx, "error", "inferred", reason, link);
                self.path.leave(Exit::Throw);
                return Ok(Arg::unknown());
            }
            if self.visited(&recv, &call.name).0 == 0 {
                self.risk();
            }
        }
        let mut returned = None;
        // Objects with a later number come from the callback.
        let mark = self.activations;
        // Sorting one item, or folding it without a start value, compares
        // nothing.
        let least = match call.name.as_str() {
            "sort" | "toSorted" => 2,
            _ if reduces && call.args.len() == 1 => 2,
            _ => 1,
        };
        let (fewest, most) = self.visited(&recv, &call.name);
        let callback = builtin::callback(&call.name).filter(|_| most >= least);
        if callback.is_none() && matches!(recv.val, Val::Object(Kind::Builtin)) {
            // An event target, for example, keeps its listeners.
            for a in call
                .args
                .iter()
                .filter(|a| matches!(a.val, Val::Func(_) | Val::Any(_)))
            {
                self.release(a, "callback", cx, 0)?;
            }
        }
        if let Some((at, required)) = callback {
            let set = matches!(recv.val, Val::Object(Kind::Set(_)));
            let args = match call.name.as_str() {
                _ if reduces => self.folded(call, &recv, &item, cx)?,
                // It compares two of them.
                "sort" | "toSorted" => vec![item.clone(), item.clone()],
                _ if set => vec![item.clone(), item.clone(), recv.clone()],
                _ => vec![item.clone(), key, recv.clone()],
            };
            let this = call.arg(at + 1).filter(|_| !reduces);
            let runs = fewest >= least;
            let each = (call.arg(at), this);
            returned = self.each_item(call, each, &args, required, runs, cx)?;
            if self.path.dead {
                return Ok(Arg::unknown());
            }
        }
        if matches!(method, Method::Array | Method::Collection) {
            let link = call.link.clone();
            let evidence = if matches!(recv.val, Val::Object(_)) {
                "proven"
            } else {
                "inferred"
            };
            let conditional = cx.clone();
            if let Some(step) = self.emit(
                &conditional,
                kind,
                evidence,
                "built-in writes its receiver",
                link,
            ) {
                step.scope = Some(recv.home);
                step.data.insert(
                    "target".into(),
                    json!(call
                        .text
                        .rsplit_once('.')
                        .map_or(call.text.as_str(), |x| x.0)),
                );
                if !recv.id.is_empty() {
                    step.data.insert("resource".into(), json!(recv.id));
                }
                if !recv.exact {
                    step.data.insert("alias".into(), json!(true));
                }
            }
            let shape = match &recv.val {
                Val::Object(Kind::Literal(shape)) => Some(shape),
                _ => recv.items(),
            };
            let pushes = call.name == "push" && recv.exact;
            let rest = call.args.iter().any(|a| matches!(a.val, Val::Rest));
            if let Some(shape) = shape {
                self.epoch += 1;
                // Only arrays and plain objects keep their items in properties.
                if shape.is_locked()
                    && !matches!(recv.val, Val::Object(Kind::Map(_) | Kind::Set(_)))
                {
                    if recv.exact && builtin::resizes(&call.name, call.args.len(), shape) {
                        let link = call.link.clone();
                        let reason = "changes a list that cannot change";
                        self.emit(cx, "error", "inferred", reason, link);
                        self.path.leave(Exit::Throw);
                        return Ok(Arg::unknown());
                    }
                    self.risk();
                }
                // Every way to the code that follows has added the same items.
                if !(pushes && !rest && self.certain(shape, cx)) {
                    shape.publish();
                }
            }
            let keeps = matches!(
                call.name.as_str(),
                "set" | "add" | "push" | "unshift" | "splice" | "fill"
            );
            let entry = match (map, &call.args[..]) {
                (true, [key, value]) => Some(self.pair(key.clone(), value.clone())),
                _ => None,
            };
            let held = match &entry {
                Some(entry) => std::slice::from_ref(entry),
                None => &call.args[..],
            };
            if let Some(items) = recv.items().filter(|_| keeps) {
                held.iter().for_each(|a| self.hold(items, a));
            }
            for a in call.args.iter().filter(|_| keeps) {
                if recv.home != Home::Local {
                    self.release(a, "stored_callback", cx, 0)?;
                }
            }
        }
        let mut fresh = call.fresh();
        if let Some(value) = &returned {
            fresh.extend(value.fresh.iter().cloned());
        }
        let mut out = match builtin::result(&call.name) {
            // There may be no such item.
            builtin::Shape::Item if map => item.join(Arg::new(Val::Undefined)),
            builtin::Shape::Item => self.element(&recv, Some(&Arg::unknown())),
            builtin::Shape::Array => {
                let at = call.link.at();
                let maps = matches!(call.name.as_str(), "map" | "flatMap");
                let known = self.every_item(&recv);
                let known = known.filter(|all| call.name == "map" || maps && all.is_empty());
                let items = match &known {
                    // It has one result for each item.
                    Some(all) if all.len() == fewest => self.shape(),
                    _ => self.items(),
                };
                match (&returned, call.name.as_str()) {
                    (Some(value), "map") if !items.is_open() => {
                        self.hold_each(&items, value, fewest, mark);
                    }
                    (Some(value), "map" | "flatMap") => {
                        self.hold(&items, value);
                        self.hold_items(&items, value);
                    }
                    // The callback is not known, or there was nothing to call it for.
                    (None, "map" | "flatMap") if !items.is_open() && fewest == 0 => {}
                    (None, "map" | "flatMap") => {
                        items.publish();
                        self.hold(&items, &Arg::unknown());
                    }
                    (_, "split" | "matchAll" | "keys") => {}
                    // The array has them under their positions.
                    (_, "entries") if !map => match self.every_item(&recv) {
                        Some(all) => {
                            for (i, item) in all.into_iter().enumerate() {
                                let at = Arg::new(Val::Num(i as f64));
                                let entry = self.pair(at, item);
                                self.hold(&items, &entry);
                            }
                        }
                        None => {
                            items.publish();
                            let entry = self.pair(Arg::unknown(), item.clone());
                            self.hold(&items, &entry);
                        }
                    },
                    (_, "values") if map => {
                        match self.every_item(&recv) {
                            Some(all) => {
                                for entry in all {
                                    let value = match entry.items() {
                                        Some(_) => self.element_at(&entry, 1),
                                        None => Arg::unknown(),
                                    };
                                    self.hold(&items, &value);
                                }
                            }
                            None => {
                                items.publish();
                                self.hold(&items, &item);
                            }
                        };
                    }
                    _ => {
                        self.hold_items(&items, &recv);
                        // Arguments in front of the values that it adds.
                        let skip = match call.name.as_str() {
                            "concat" => 0,
                            "with" => 1,
                            "toSpliced" => 2,
                            _ => call.args.len(),
                        };
                        for a in call.args.iter().skip(skip) {
                            self.hold(&items, a);
                            self.hold_items(&items, a);
                        }
                    }
                }
                Arg::object(
                    Kind::Array(items),
                    format!("{at}:{}::{}", call.link.column, call.name),
                    Home::Local,
                )
            }
            builtin::Shape::Plain => {
                if matches!(
                    call.name.as_str(),
                    "sort" | "reverse" | "fill" | "set" | "add"
                ) {
                    recv
                } else if reduces {
                    // Without a round the start value is the result. Without
                    // a start value the first item takes its place.
                    let start = call.arg(1).cloned().unwrap_or(item);
                    match returned {
                        // The last round decides.
                        Some(value) if fewest >= least => value,
                        Some(value) => start.join(value),
                        None => start,
                    }
                } else {
                    call.plain()
                }
            }
        };
        out.fresh.extend(fresh);
        Ok(out)
    }

    /// The accumulator and the item that a round of `reduce` gets. The first
    /// round starts with the given value, the next ones with a result.
    fn folded(
        &mut self,
        call: &Call<'a>,
        list: &Arg<'a>,
        item: &Arg<'a>,
        cx: &Cx,
    ) -> Result<Vec<Arg<'a>>> {
        /// Results that are followed one by one.
        const ROUNDS: usize = 3;
        let mut all = self.every_item(list);
        if call.name == "reduceRight" {
            all.iter_mut().for_each(|all| all.reverse());
        }
        let (start, item) = match (call.arg(1), &mut all) {
            (Some(start), _) => (start.clone(), item.clone()),
            (None, Some(all)) if !all.is_empty() => {
                let first = all.remove(0);
                let rest = all.iter().cloned().reduce(Arg::join);
                (first, rest.unwrap_or_else(|| item.clone()))
            }
            _ => (item.clone(), item.clone()),
        };
        let rounds = all.map(|all| all.len());
        // Without a start value the first item has no round of its own.
        let skipped = usize::from(call.arg(1).is_none());
        let index = |round: usize| match (rounds, call.name.as_str()) {
            (Some(count), "reduceRight") => Arg::new(Val::Num((count - round) as f64)),
            (None, "reduceRight") => Arg::unknown(),
            _ => Arg::new(Val::Num((round - 1 + skipped) as f64)),
        };
        let only = match rounds {
            Some(1) => index(1),
            _ => Arg::unknown(),
        };
        let Some(Val::Func(c)) = call.arg(0).map(|a| &a.val) else {
            return Ok(vec![start, item, only, list.clone()]);
        };
        let cx = cx.repeated(false);
        let (mut given, mut last) = (start.clone(), start);
        for round in 1..rounds.unwrap_or(usize::MAX) {
            if round > ROUNDS || self.silent > 1 {
                given = given.join(Arg::unknown());
                break;
            }
            let args = [last.clone(), item.clone(), index(round), list.clone()];
            let run = |e: &mut Self| {
                let this = c.receiver(None);
                e.again(|e| e.callback_on(call, c, this, &args, &cx, Use::Value))
            };
            let next = self.quietly(run)?;
            if next.identical(&last) {
                break;
            }
            given = given.join(next.clone());
            last = next;
        }
        Ok(vec![given, item, only, list.clone()])
    }

    /// Put what a callback has returned into a list, once for each round. Every
    /// round creates objects of its own.
    fn hold_each(&mut self, items: &Rc<Shape<'a>>, value: &Arg<'a>, count: usize, mark: usize) {
        for round in 0..count {
            let own = match round {
                0 => value.clone(),
                _ => self.another(value, (round, mark), &mut HashMap::new()),
            };
            self.hold(items, &own);
        }
    }

    /// The same object from another round. Objects in it that several names share
    /// stay one object.
    fn another(
        &mut self,
        value: &Arg<'a>,
        (round, mark): (usize, usize),
        known: &mut HashMap<*const Shape<'a>, Rc<Shape<'a>>>,
    ) -> Arg<'a> {
        let Some(shape) = value.state().cloned() else {
            return value.clone();
        };
        let made = value.home == Home::Local && shape.born.frame > mark;
        if !made {
            return value.clone();
        }
        let next = match known.get(&Rc::as_ptr(&shape)) {
            Some(next) => next.clone(),
            None => {
                self.work += 1 + shape.len();
                if self.work > MAX_WORK || known.len() >= OBJECTS {
                    // Nobody can tell the objects of both rounds apart.
                    self.limited = true;
                    shape.blur();
                    return value.clone();
                }
                let next = shape.twin(self.here);
                self.shapes.push(next.clone());
                known.insert(Rc::as_ptr(&shape), next.clone());
                for (name, part) in next.entries() {
                    if part.state().is_some() {
                        let part = self.another(&part, (round, mark), known);
                        next.replace(&name, part);
                    }
                }
                next
            }
        };
        let val = match &value.val {
            Val::Object(kind) => Val::Object(kind.with(next)),
            other => other.clone(),
        };
        Arg {
            val,
            id: format!("{}#{round}", value.id),
            ..value.clone()
        }
    }

    /// Run the callback of a built-in for every item of a list, with the
    /// receiver that the call names for it. A list that may be empty does not
    /// have to run it, so a throw in the callback ends nothing here then.
    pub(super) fn each_item(
        &mut self,
        call: &Call<'a>,
        (callback, this): (Option<&Arg<'a>>, Option<&Arg<'a>>),
        args: &[Arg<'a>],
        required: bool,
        runs: bool,
        cx: &Cx,
    ) -> Result<Option<Arg<'a>>> {
        let Some(a) = callback else { return Ok(None) };
        let before = self.path.clone();
        let (first, mark) = (self.steps.len(), self.risks.len());
        let cx = cx.repeated(false);
        let returned = self.again(|e| match &a.val {
            Val::Func(c) => {
                // It takes the place of the object that has the method.
                let this = match this {
                    None => c.receiver(None),
                    given => c.with(given.cloned()),
                };
                let usage = Use::Value;
                e.callback_on(call, c, this, args, &cx, usage).map(Some)
            }
            // A text or a plain value takes the place of an optional one.
            _ if required || a.callable() => e.unknown_callback(call, a, &cx).map(|()| None),
            _ => Ok(None),
        })?;
        self.grouped(first, control::ROUND);
        let end = std::mem::replace(&mut self.path, before);
        if runs && end.fails() {
            match self.stuck(&end, first, mark) {
                true => self.path.dead = true,
                false => self.path.leave(Exit::Throw),
            }
        }
        Ok(returned)
    }

    /// The items of an object with a length, as `Array.from` reads them.
    pub(super) fn array_like(
        &mut self,
        call: &Call<'a>,
        object: &Arg<'a>,
        shape: &Rc<Shape<'a>>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        /// Longer lists only keep the items that they name.
        const MOST: f64 = 32.0;
        let items = self.shape();
        let fixed = |name: &str| !(shape.is_doubted(name) || shape.is_loose(name));
        let mut length = shape.prop("length").filter(|_| fixed("length"));
        if shape.has_accessor("length") {
            length = Some(self.own_value(call, object, (shape, "length"), cx)?);
        }
        let length = match length.map(|l| l.val) {
            Some(Val::Num(n)) => Some(n.trunc().max(0.0)),
            None if !shape.is_open() && fixed("length") => Some(0.0),
            _ => None,
        };
        let known = object.exact && !shape.is_open();
        match length.filter(|n| known && *n <= MOST) {
            Some(length) => {
                for i in 0..length as usize {
                    if self.path.dead {
                        break;
                    }
                    let name = i.to_string();
                    let item = self.own_value(call, object, (shape, &name), cx)?;
                    let item = match fixed(&name) {
                        true => item,
                        false => item.join(Arg::unknown()),
                    };
                    self.hold(&items, &item);
                }
            }
            None => {
                items.publish();
                let numbered = |name: &str| name.parse::<u32>().is_ok();
                let inner = cx.guarded("the list reaches this item");
                for name in shape.names().into_iter().filter(|name| numbered(name)) {
                    let item = self.aside(&object.sources(), |e| {
                        e.own_value(call, object, (shape, &name), &inner)
                    })?;
                    self.hold(&items, &item);
                }
                self.hold(&items, &Arg::unknown());
            }
        }
        let out = Arg::object(Kind::Array(items), String::new(), Home::Local);
        Ok(Arg {
            fresh: object.sources(),
            ..out
        })
    }

    /// The results of `Array.from` with a function for every item.
    pub(super) fn mapped(
        &mut self,
        call: &Call<'a>,
        from: &Arg<'a>,
        items: &Rc<Shape<'a>>,
        cx: &Cx,
    ) -> Result<()> {
        let all = self.every_item(from);
        let count = all.as_ref().map(Vec::len);
        if count == Some(0) {
            return Ok(());
        }
        let args = [self.element(from, None), Arg::unknown()];
        let each = (call.arg(1), call.arg(2));
        let mark = self.activations;
        let value = self.each_item(call, each, &args, false, count.is_some(), cx)?;
        match (value, count) {
            (Some(value), Some(count)) => {
                self.hold_each(items, &value, count, mark);
            }
            (value, _) => {
                items.publish();
                self.hold(items, &value.unwrap_or_else(Arg::unknown));
            }
        }
        Ok(())
    }

    /// Items of a new array. A single number is its length.
    pub(super) fn listed_arguments(&mut self, call: &Call<'a>) -> Rc<Shape<'a>> {
        let items = self.shape();
        let known = match &call.args[..] {
            [Arg {
                val: Val::Num(length),
                ..
            }] => *length == 0.0,
            // Any other object or plain value is the only item.
            [one] => !matches!(
                one.val,
                Val::Unknown | Val::Rest | Val::Object(Kind::Unknown | Kind::Builtin)
            ),
            all => !all.iter().any(|a| matches!(a.val, Val::Rest)),
        };
        if !known {
            items.publish();
        }
        for a in &call.args {
            let length = call.args.len() == 1 && matches!(a.val, Val::Num(_));
            if !(length || matches!(a.val, Val::Rest)) {
                self.hold(&items, a);
            }
        }
        items
    }

    /// Items of a container that a constructor fills from another one.
    pub(super) fn filled(&mut self, call: &Call<'a>) -> Rc<Shape<'a>> {
        let items = self.shape();
        if let Some(from) = call.arg(0) {
            self.hold_items(&items, from);
        }
        items
    }
}
