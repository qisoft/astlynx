"""Offline behavior probes and opt-in verified agent decisions on a fixed TS corpus."""

import argparse
import json
import random
import tempfile
from pathlib import Path

import agent_benchmark as bench
from benchmark_tools import Tools, identifier

SOURCES = {
    "entry.ts": """import { persist as store } from './storage'
import { notify } from './events'
export function checkout() {
  store()
  notify()
}
export function submit() { checkout() }
export function expired(deadline: number, now = Date.now()) {
  return deadline <= now
}
export function attempt(callback: () => void) {
  callback()
}
export function arrange(items: number[]) {
  items.push(1)
  return () => items.pop()
}
export function check(input: number) {
  if (input < 0) throw 'negative'
  return input
}
""",
    "storage.ts": """declare const db: { insert(id: number): void }
export function persist() { db.insert(1) }
export function callback() { db.insert(2) }
""",
    "events.ts": """declare const bus: { emit(name: string): void }
export function notify() { bus.emit('placed') }
""",
    "counter.ts": """export class Counter {
  private cursor = 0
  next() { return this.cursor++ }
  peek() { return this.cursor }
}
export function sum(items: number[]) {
  let total = 0
  for (let i=0; i<items.length; i++) total += items[i]
  return total
}
""",
    "random.ts": """export function choose() { return Math.random() > 0.5 }
""",
}

# The question, decision and supporting source locations are authored independently
# of the graph. The last two columns are offline projection and evidence probes.
CASES = [
    ("checkout", "Can retry emit another event?", "yes", ["events.ts:2"], "effects,idempotence", ["event", "inferred", "events.ts:2"]),
    ("submit", "Can this reach a database write?", "yes", ["storage.ts:2"], "effects", ["db.write", "storage.ts:2"]),
    ("expired", "Does it consult the clock when now is an explicit number?", "no", ["entry.ts:8"], "effects,signature", ["now === undefined"]),
    ("attempt", "Does this necessarily invoke storage.callback?", "no", ["entry.ts:12"], "unknowns", ["parameter callback"]),
    ("arrange", "Does it mutate the input before returning? Cite the immediate write.", "yes", ["entry.ts:15"], "mutations", ["argument", "entry.ts:15"]),
    ("arrange", "Is pop deferred to a returned function? Cite pop.", "yes", ["entry.ts:16"], "mutations", ["returned_callback", "items.pop"]),
    ("next", "Does reading the next value modify receiver state?", "yes", ["counter.ts:3"], "mutations,idempotence", ["receiver", "this.cursor++"]),
    ("sum", "Does the loop increment a local index? Cite the loop.", "yes", ["counter.ts:8"], "mutations", ["local", "i++"]),
    ("check", "Does a negative argument cause an explicit throw?", "yes", ["entry.ts:19"], "throws", ["input < 0", "error", "proven"]),
    ("choose", "Is the result determined by arguments alone?", "no", ["random.ts:1"], "determinism,effects", ["Math.random"]),
    ("cursor", "Does the field have a read-modify-write site? Cite that site only.", "yes", ["counter.ts:3"], "state", ["read_write", "counter.ts:3"]),
    ("persist", "Does submit depend on it through checkout? Cite both call sites.", "yes", ["entry.ts:4", "entry.ts:7"], "impact", ["depth=2", "entry.ts:4", "entry.ts:7"]),
]
MODES = ("rg", "rg-lsp", "classic", "full", "projection")
PRESETS = {
    "checkout": "retry", "submit": "retry", "expired": "cache", "attempt": "debug",
    "arrange": "parallelize", "next": "retry", "sum": "parallelize", "check": "debug",
    "choose": "cache", "cursor": "state", "persist": "refactor",
}
FULL = "signature,type,callers,callees,references,impact,effects,properties,paths,state"


class Reader(Tools):
    def __init__(self, root, binary, mode, name):
        super().__init__(root, SOURCES, "rg", "understand", name, "plain", binary)
        self.regime = mode
        self.source_lines = 0

    def warm(self):
        if self.regime in ("classic", "full", "projection"):
            self.used_ast = True
            self.run([self.binary, "index", str(self.root)])
        else:
            self.grep(self.name)

    def invoke(self, op, *args):
        if op in ("read", "rg"):
            text = super().invoke(op, *args)
            self.source_lines += len(text.splitlines())
            return text
        if self.regime == "rg-lsp" and op in ("find_symbol", "find_references", "go_to_definition"):
            return self.semantic(op, *args)
        if self.regime == "classic" and op in ("explain", "callers", "impact", "effects"):
            name, = args
            cmd = [op, str(self.root), identifier(name)]
        elif op == "inspect" and self.regime in ("full", "projection"):
            if self.regime == "full":
                name, = args
                fields = FULL
            else:
                name, fields = args
                if not isinstance(fields, str) or not fields or not all(f.isidentifier() for f in fields.split(",")):
                    raise ValueError("expected comma-separated fields")
            cmd = ["inspect", str(self.root), identifier(name), "--select", fields]
        else:
            raise ValueError("unavailable operation")
        self.used_ast = True
        return self.run([self.binary, *cmd])


def task_prompt(mode, case):
    extra = {
        "rg": "",
        "rg-lsp": '["find_symbol",name], ["find_references",file,line,column], ["go_to_definition",file,line,column].',
        "classic": '["explain",name], ["callers",name], ["impact",name], ["effects",name].',
        "full": '["inspect",name] for the full symbol card.',
        "projection": '["inspect",name,fields] with a comma-separated string choosing signature,type,callers,callees,references,impact,effects,properties,paths,state,unknowns,throws,mutations,idempotence,determinism,purity.',
    }[mode]
    return f"""For {case[0]} in the TypeScript project, answer this question. {case[1]}
Assume ordinary built-ins and arrays. Files: {', '.join(SOURCES)}.
Use ["rg",name] for literal search and ["read",file] for a numbered file. {extra}
Return ["done",["yes" or "no", "file.ts:line", ...]] with only the decisive sites.
For transitive effects cite the final operation. For callbacks cite the invocation.
If you cannot decide return ["done",["unknown"]]. Never execute code."""


def correct(case, answer):
    return bool(answer) and answer[0] == case[2] and sorted(answer[1:]) == sorted(case[3])


def probe(reader, case, encoding=None):
    # A transport / information check only. No simulated agent pass rate.
    name, _, _, _, fields, fragments = case
    mode = reader.regime
    if mode == "rg":
        outputs = [reader.invoke("rg", name)]
        # Read matching files, then follow their local imports once.
        matched = {line.split(":")[0] for line in outputs[0].splitlines()}
        for file in sorted(matched):
            outputs.append(reader.invoke("read", file))
        for file in sorted(SOURCES.keys() - matched):
            if any(f"from './{Path(file).stem}'" in text for text in outputs):
                outputs.append(reader.invoke("read", file))
    elif mode in ("default", "intent"):
        reader.used_ast = True
        options = ["--intent", PRESETS[name]] if mode == "intent" else []
        outputs = [reader.run([reader.binary, "inspect", str(reader.root), name, *options])]
    elif mode == "classic":
        outputs = [reader.invoke("explain", name)]
    elif mode == "full":
        outputs = [reader.invoke("inspect", name)]
    else:
        outputs = [reader.invoke("inspect", name, fields)]
    text = "\n".join(outputs)
    result = {"mode": mode, "question": case[1], "symbol": name,
              "bytes": sum(len(x.encode()) for x in outputs), "queries": len(outputs)}
    if encoding:
        result["stdout_tokens"] = sum(len(encoding.encode_ordinary(x)) for x in outputs)
    if mode == "rg":
        result["source_lines"] = reader.source_lines
    else:
        result["missing_fragments"] = [s for s in fragments if s not in text]
    if mode in ("full", "projection") and result["missing_fragments"]:
        raise AssertionError((result, text))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/astlynx"))
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--tokens", action="store_true", help="Count offline output with tiktoken o200k_base")
    parser.add_argument("--provider", choices=("codex", "claude"))
    parser.add_argument("--model")
    parser.add_argument("--trials", type=int, default=1)
    parser.add_argument("--modes", nargs="+", choices=MODES)
    args = parser.parse_args()
    args.binary = str(args.binary.resolve())
    encoding = None
    if args.tokens:
        if args.live:
            parser.error("live sessions use provider counters")
        import tiktoken
        encoding = tiktoken.get_encoding("o200k_base")
    if args.trials < 1 or (args.live and not (args.provider and args.model)):
        parser.error("positive trials and explicit provider and model for live runs required")
    modes = args.modes or (MODES if args.live else ["rg", "classic", "default", "intent", "full", "projection"])
    if "rg-lsp" in modes and args.live:
        import shutil
        for program in ("agent-lsp", "typescript-language-server"):
            if not shutil.which(program):
                parser.error(f"{program} required for rg-lsp")
    if not args.live and "rg-lsp" in modes:
        parser.error("rg-lsp requires live sessions")
    args.transport, args.rates, args.turns = "cli", None, 10
    jobs = [(trial, i, mode) for trial in range(1, args.trials+1)
            for i in range(len(CASES)) for mode in modes]
    random.Random(42).shuffle(jobs)
    rows = []
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        root = Path(tmp).resolve() / "src"
        root.mkdir()
        for file, text in {**SOURCES, "tsconfig.json": bench.TSCONFIG}.items():
            (root / file).write_text(text)
        for trial, i, mode in jobs:
            case = CASES[i]
            reader = Reader(root, args.binary, mode, case[0])
            try:
                if args.live:
                    row = bench.evaluate(reader, args, trial, "warm", case_id=i,
                        task_prompt=task_prompt(mode, case),
                        verifier=lambda root, name, task, answer: correct(case, answer))
                    row["raw_search_and_read_lines"] = reader.source_lines
                    rows.append(row)
                else:
                    row = probe(reader, case, encoding)
                print(json.dumps(row), flush=True)
            finally:
                reader.close()
    if args.live:
        for mode in modes:
            group = [r for r in rows if r["regime"] == mode]
            summary = bench.summarize(group)
            summary["successes_without_file_read"] = sum(
                r["status"] == "pass" and not r["reads"] for r in group)
            summary["wrong_yes_no"] = sum(
                r.get("answer", [None])[:1] in (["yes"], ["no"])
                and r["answer"][0] != CASES[r["case_id"]][2] for r in group)
            print(json.dumps({"mode": mode, "summary": summary}))


if __name__ == "__main__":
    main()
