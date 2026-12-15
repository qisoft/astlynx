//! Optional fact producer. A fresh instance has no host imports or WASI.
use super::*;
use wasmtime::{Config, Engine, Instance, Module, Store, StoreLimitsBuilder};
pub(crate) struct Analyzer(Module);
#[derive(Deserialize)]
struct Record {
    kind: String,
    name: String,
    start: usize,
    end: usize,
    #[serde(default)]
    detail: String,
}
impl Analyzer {
    pub fn compile(bytes: &[u8]) -> Result<Self> {
        let engine = Engine::new(Config::new().consume_fuel(true))?;
        let module = Module::new(&engine, bytes)?;
        ensure!(
            module.imports().next().is_none(),
            "analyzers cannot import host functions"
        );
        let a = Self(module);
        a.instance()?;
        Ok(a)
    }
    fn instance(&self) -> Result<(Store<wasmtime::StoreLimits>, Instance)> {
        let mut store = Store::new(
            self.0.engine(),
            StoreLimitsBuilder::new()
                .memory_size(16 << 20)
                .table_elements(4096)
                .memories(1)
                .tables(1)
                .build(),
        );
        store.limiter(|s| s);
        store.set_fuel(20_000_000)?;
        let instance = Instance::new(&mut store, &self.0, &[])?;
        instance
            .get_memory(&mut store, "memory")
            .context("missing memory")?;
        instance.get_typed_func::<i32, i64>(&mut store, "analyze")?;
        Ok((store, instance))
    }
    pub fn append(
        &self,
        s: &str,
        owners: &[(std::ops::Range<usize>, String)],
        facts: &mut Vec<parser::Fact>,
    ) -> Result<()> {
        let (mut store, instance) = self.instance()?;
        let mem = instance
            .get_memory(&mut store, "memory")
            .context("missing memory")?;
        mem.write(&mut store, 0, s.as_bytes())?;
        let pair = instance
            .get_typed_func::<i32, i64>(&mut store, "analyze")?
            .call(&mut store, s.len() as i32)? as u64;
        let (offset, len) = ((pair >> 32) as usize, pair as u32 as usize);
        ensure!(len <= 1 << 20, "analyzer output limit");
        let records: Vec<Record> = serde_json::from_slice(
            mem.data(&store)
                .get(offset..offset + len)
                .context("invalid analyzer range")?,
        )?;
        ensure!(records.len() <= 4096, "too many analyzer facts");
        let mut lines = vec![0];
        lines.extend(s.match_indices('\n').map(|(i, _)| i + 1));
        for f in records {
            let text = s
                .get(f.start..f.end)
                .context("invalid analyzer source range")?;
            let kind = [
                "calls",
                "model",
                "definitions",
                "references",
                "types",
                "imports",
                "implementations",
                "diagnostics",
            ]
            .into_iter()
            .find(|k| *k == f.kind)
            .context("unsupported analyzer fact")?;
            let line = lines.partition_point(|i| *i <= f.start);
            let owner = owners
                .iter()
                .rev()
                .find(|(range, _)| range.contains(&f.start))
                .map(|(_, name)| name.as_str())
                .unwrap_or("<module>");
            facts.push(parser::Fact {
                kind,
                name: f.name,
                owner: owner.into(),
                line,
                col: f.start - lines[line - 1] + 1,
                detail: if f.detail.is_empty() {
                    text.chars().take(320).collect()
                } else {
                    f.detail
                },
            });
        }
        Ok(())
    }
}
