//! Memory with numbers that calls fill, and the arrays that show it.
use super::{calls::Call, *};

/// What the identity of a part of some memory ends with.
const VIEWS: [&str; 2] = [".buffer", ".subarray()"];

impl<'a> Engine<'a, '_, '_> {
    /// A built-in changes an object that it was given. The sources belong to
    /// numbers that go into its memory.
    pub(super) fn writes_argument(
        &mut self,
        call: &Call<'a>,
        object: &Arg<'a>,
        sources: Option<&BTreeSet<String>>,
        cx: &Cx,
    ) {
        let link = call.link.clone();
        let reason = "built-in writes its argument";
        let kind = match sources {
            Some(_) => "mutation.array",
            None => "mutation.assign",
        };
        if let Some(step) = self.emit(cx, kind, "proven", reason, link) {
            step.scope = Some(object.home);
            step.data.insert("target".into(), json!(object.id));
            if !object.id.is_empty() {
                step.data.insert("resource".into(), json!(object.id));
            }
        }
        self.epoch += 1;
        let Some(sources) = sources else { return };
        if let Some(shape) = object.shared() {
            shape.blur();
            shape.mix(sources.iter().cloned().collect::<Vec<_>>());
        }
        self.pour(object, sources.clone());
    }

    /// Something with these sources goes into memory that has no known items.
    pub(super) fn pour(&mut self, memory: &Arg<'a>, sources: BTreeSet<String>) {
        if !memory.id.is_empty() && memory.state().is_none() {
            let root = self.memory(&memory.id);
            self.poured.entry(root).or_default().extend(sources);
        }
    }

    /// The memory behind an array of numbers, or behind a part of one.
    fn memory(&self, id: &str) -> String {
        let mut id = id;
        // A view of a view shows the same numbers.
        for _ in 0..=self.views.len() {
            while let Some(whole) = VIEWS.iter().find_map(|part| id.strip_suffix(part)) {
                id = whole;
            }
            match self.views.get(id) {
                Some(whole) => id = whole,
                None => break,
            }
        }
        id.to_owned()
    }

    /// A buffer depends on what a call has written into it.
    pub(super) fn filled_up(&self, mut value: Arg<'a>) -> Arg<'a> {
        if !value.id.is_empty() && !self.poured.is_empty() {
            let sources = self.poured.get(&self.memory(&value.id));
            value.fresh.extend(sources.into_iter().flatten().cloned());
        }
        value
    }

    /// A new array of numbers. It can show the memory of its first argument.
    pub(super) fn memory_of(&mut self, call: &Call<'a>, path: &str, mut out: Arg<'a>) -> Arg<'a> {
        // Later calls can fill it.
        out.id = format!("{}:{}::buffer", call.link.at(), call.link.column);
        let given = call.arg(0).filter(|a| {
            let plain = matches!(a.val, Val::Object(Kind::Builtin) | Val::Unknown);
            plain && !a.id.is_empty() && !matches!(path, "ArrayBuffer" | "Buffer.alloc")
        });
        if let Some(given) = given {
            // Copies are no views, but only the types tell them apart.
            self.views.insert(out.id.clone(), given.id.clone());
            if given.id.ends_with(".buffer") {
                out.home = given.home;
            }
            return self.filled_up(out);
        }
        out
    }
}
