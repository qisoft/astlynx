//! Promises and transactions: when their steps run, who sees a failure and what
//! is already done by then.
use super::semantics::steps;
use super::*;

#[test]
fn a_transaction_covers_only_the_database() {
    let (v, _) = steps(
        "export function run(){ return db.transaction(async () => { await db.insert(1); await fetch('/charge', { method: 'POST' }); bus.emit('charged') }) }",
        "retry",
    );
    assert_eq!(v["protection"]["effects_outside_transactions"], 2, "{v}");
}

#[test]
fn a_promise_that_is_awaited_twice_fails_twice() {
    let caught = |body: &str| {
        let code = "async function save(){ await 0; throw new Error() }\nexport async function run(){ const p = save(); ";
        let (v, _) = steps(&format!("{code}{body} }}"), "retry");
        let all = v["sequence"]["items"].as_array().unwrap().clone();
        let error = all.iter().find(|s| s["kind"] == "error").unwrap();
        error["caught"] == true
    };
    assert!(caught("try { await p } catch {}"));
    assert!(!caught("try { await p } catch {} await p"));
    assert!(!caught(
        "try { await p } catch {} if (globalThis.x) bus.emit(1); await p"
    ));
    assert!(!caught(
        "try { await Promise.race([p, 1]) } catch {} await Promise.all([p])"
    ));
    assert!(caught("const q = p.catch(() => 1); await q"));
}

#[test]
fn a_transaction_covers_what_its_callback_waits_for() {
    let outside = |body: &str| {
        let code = format!("async function save(){{ await 0; db.insert(1) }}\nexport async function run(){{ await db.transaction({body}) }}");
        let (v, _) = steps(&code, "retry");
        v["protection"]["effects_outside_transactions"].clone()
    };
    assert_eq!(outside("() => db.insert(1)"), 0);
    assert_eq!(outside("async () => { await 0; db.insert(1) }"), 0);
    assert_eq!(outside("() => save()"), 0);
    assert_eq!(outside("() => save().then(() => db.insert(2))"), 0);
    assert_eq!(outside("() => { setTimeout(() => db.insert(1), 0) }"), 1);
    assert_eq!(outside("async () => { save() }"), 1);
    assert_eq!(outside("async () => { const p = save() }"), 1);
}

#[test]
fn a_rejection_follows_its_promise() {
    let left = |body: &str| {
        let code = format!(
            "async function fail(){{ throw new Error() }}\nexport async function run(){{ {body} }}"
        );
        let (v, _) = steps(&code, "retry");
        let rows = v["sequence"]["items"].as_array().unwrap().clone();
        let error = rows.iter().find(|r| r["kind"] == "error").unwrap();
        (error["caught"] == true, v["after_failure"].to_string())
    };
    // The executor goes on, and whoever awaits the promise sees the failure.
    let (caught, after) = left("db.insert(1); await new Promise((_, reject) => reject(1))");
    assert!(!caught && after.contains("db.write"), "{after}");
    let (caught, _) = left("try { await new Promise((_, reject) => reject(1)) } catch {}");
    assert!(caught);
    let (caught, _) = left("try { new Promise((_, reject) => reject(1)) } catch {}");
    assert!(!caught);
    // Each promise of a chain has its own failure.
    let throws = "const p = Promise.resolve().then(() => { throw new Error() });";
    assert!(left(&format!("{throws} try {{ await p }} catch {{}}")).0);
    assert!(!left(&format!("{throws} await p")).0);
    assert!(left(&format!("{throws} await p.catch(() => 1)")).0);
    assert!(!left(&format!("{throws} p.catch(() => 1); await p")).0);
    // Another input that fulfills consumes it.
    for list in [
        "any([Promise.reject(1), Promise.resolve(2)])",
        "race([1, Promise.reject(1)])",
    ] {
        let (caught, after) = left(&format!("db.insert(1); await Promise.{list}"));
        assert!(caught && !after.contains("db.write"), "{list}: {after}");
    }
    assert!(!left("await Promise.any([Promise.reject(1)])").0);
    assert!(!left("await Promise.race([fail(), 1])").0);
    // What ran before the await is done when the failure shows.
    let (_, after) = left("const p = fail(); db.insert(1); await p");
    assert!(after.contains("db.write"), "{after}");
}

#[test]
fn a_stored_promise_goes_on_once_the_code_gives_way() {
    let order = |body: &str| {
        let code = format!("async function save(){{ await 0; db.insert(1) }}\nexport async function run(){{ {body} }}");
        let (_, mut kinds) = steps(&code, "retry");
        kinds.retain(|k| k != "await");
        kinds
    };
    let all = order("const p = save(); await 0; bus.emit(1); await p");
    assert_eq!(all, ["db.write", "event"]);
    let all = order("const p = save(); bus.emit(1); await 0; await p");
    assert_eq!(all, ["event", "db.write"]);
}

#[test]
fn a_rejection_is_caught_where_it_is_awaited() {
    let caught = |code: &str| {
        let (v, _) = steps(code, "retry");
        let rows = v["sequence"]["items"].as_array().unwrap();
        let row = rows.iter().find(|r| r["kind"] == "error");
        row.unwrap_or_else(|| panic!("{v}"))["caught"] == true
    };
    let fail = "function fail(){ return Promise.reject(1) }\nasync function late(){ await 0; throw new Error() }\n";
    let run = |body: &str| caught(&format!("{fail}export async function run(){{ {body} }}"));
    assert!(!run("try { fail() } catch {}"));
    assert!(run("try { await fail() } catch {}"));
    assert!(run("const p = fail(); try { await p } catch {}"));
    assert!(run("const p = Promise.reject(1); try { await p } catch {}"));
    assert!(run("const p = late(); try { await p } catch {}"));
    assert!(!run("const p = late(); try { p } catch {}"));
    assert!(run("fail().catch(() => 1)"));
    assert!(!run("const p = fail(); await p"));
}

#[test]
fn a_stored_promise_goes_on_behind_the_code_around_it() {
    let save = "async function save(){ await 0; db.insert(1) }\n";
    let run = |body: &str| {
        let (v, mut kinds) = steps(
            &format!("{save}export async function run(list){{ {body} }}"),
            "retry",
        );
        kinds.retain(|k| k != "await");
        (v["after_failure"].to_string(), kinds)
    };
    let (_, kinds) = run("const p = save(); bus.emit(1); await p");
    assert_eq!(kinds, ["event", "db.write"]);
    // The request can fail before and after the write.
    let (left, _) = run("const p = save(); await fetch('/x', { method: 'POST' }); await p");
    assert!(left.contains("same time"), "{left}");
    for wait in [
        "await p",
        "await Promise.all([p])",
        "await Promise.allSettled([p])",
    ] {
        let (left, kinds) = run(&format!("const p = save(); {wait}; await fetch('/x')"));
        assert_eq!(kinds, ["db.write", "network"]);
        assert!(!left.contains("same time"), "{wait}: {left}");
    }
    let (left, _) = run("await Promise.all(list.map(() => save())); await fetch('/x')");
    assert!(!left.contains("same time"), "{left}");
    let (left, _) =
        run("const start = () => save(); const p = start(); await fetch('/x'); await p");
    assert!(left.contains("same time"), "{left}");
}

#[test]
fn a_wait_without_end_is_no_failure() {
    let (_, all) = steps(
        "async function wait(){ await Promise.race([]) }\nexport async function run(){ db.insert(1); try { await wait() } catch { bus.emit(1) } }",
        "retry",
    );
    assert!(!all.iter().any(|kind| kind == "event"), "{all:?}");
}

#[test]
fn a_resolved_promise_is_the_same_promise() {
    let (v, _) = steps(
        "export async function run(){ const p = Promise.reject(1); try { await Promise.resolve(p) } catch {} }",
        "retry",
    );
    let error = &v["sequence"]["items"][0];
    assert_eq!(
        (&error["kind"], &error["caught"]),
        (&json!("error"), &json!(true))
    );
}

/// The kinds of all steps besides waiting, whether each error is caught, and
/// what a failure leaves behind.
fn outcome(body: &str) -> (Vec<String>, Vec<bool>, String) {
    let (v, mut kinds) = steps(
        &format!("export async function run(flag){{ {body} }}"),
        "retry",
    );
    kinds.retain(|k| k != "await");
    let rows = v["sequence"]["items"].as_array().unwrap();
    let errors = rows.iter().filter(|r| r["kind"] == "error");
    let caught = errors.map(|r| r["caught"] == true).collect();
    (kinds, caught, v["after_failure"].to_string())
}

#[test]
fn nothing_follows_a_promise_that_never_settles() {
    for wait in [
        "await new Promise(() => {})",
        "await new Promise((resolve) => resolve(Promise.race([])))",
        "await { then(){} }",
    ] {
        let (kinds, ..) = outcome(&format!("{wait}; db.insert(1)"));
        assert!(kinds.is_empty(), "{wait}: {kinds:?}");
    }
    // Some other code can still settle these.
    for wait in [
        "await new Promise((resolve) => { globalThis.done = resolve })",
        "await new Promise(function () { globalThis.done = arguments[0] })",
    ] {
        let (kinds, ..) = outcome(&format!("{wait}; db.insert(1)"));
        assert!(kinds.contains(&"db.write".into()), "{wait}: {kinds:?}");
    }
}

#[test]
fn a_settled_promise_ignores_later_errors() {
    let (_, caught, left) =
        outcome("db.insert(1); await new Promise((resolve) => { resolve(1); throw Error() })");
    assert_eq!(caught, [true]);
    assert!(!left.contains("db.write"), "{left}");
    let (_, caught, left) = outcome(
        "db.insert(1); await new Promise((resolve) => { if (flag) resolve(1); throw Error() })",
    );
    assert_eq!(caught, [false]);
    assert!(left.contains("db.write"), "{left}");
}

#[test]
fn each_promise_needs_its_own_handler() {
    let caught = |body: &str| outcome(&format!("const p = Promise.reject(1); {body}")).1;
    let next = "const q = p.then((x) => x); p.catch(() => {});";
    assert_eq!(caught(next), [false]);
    assert_eq!(caught(&format!("{next} await q")), [false]);
    assert_eq!(caught(&format!("{next} q.catch(() => {{}})")), [true]);
    let inside = "async function save(){ try { throw 1 } catch {} } const q = save(); await q";
    assert_eq!(outcome(inside).1, [true]);
}

#[test]
fn an_object_with_a_then_method_settles_a_promise() {
    let then = "{ then(resolve){ db.insert(1); resolve(false) } }";
    for value in [
        then.to_owned(),
        format!("Promise.resolve({then})"),
        format!("new Promise((resolve) => resolve({then}))"),
        format!("(async () => ({then}))()"),
        format!("Promise.resolve(1).then(() => ({then}))"),
    ] {
        let (kinds, ..) = outcome(&format!("if (!(await {value})) bus.emit(1)"));
        assert_eq!(kinds, ["db.write", "event"], "{value}");
    }
    let (kinds, caught, _) =
        outcome("await { then(_, reject){ db.insert(1); reject(1) } }; bus.emit(1)");
    assert_eq!((kinds.len(), &caught[..]), (2, &[false][..]));
}

#[test]
fn a_list_settles_in_its_own_order() {
    let (_, caught, left) = outcome("db.insert(1); await Promise.any([])");
    assert_eq!(caught, [false]);
    assert!(left.contains("db.write"), "{left}");
    let (kinds, ..) =
        outcome("await Promise.race([Promise.reject(1), Promise.resolve(2)]); db.insert(1)");
    assert_eq!(kinds, ["error"]);
    // Only the first argument is the list.
    let (_, caught, _) = outcome("try { await Promise.all([], [Promise.reject(1)]) } catch {}");
    assert_eq!(caught, [false]);
}

#[test]
fn a_loop_waits_for_one_item_after_the_other() {
    let list = "[Promise.resolve(1), Promise.reject(2)]";
    let (_, caught, _) = outcome(&format!(
        "try {{ for await (const x of {list}) {{ break }} }} catch {{}}"
    ));
    assert_eq!(caught, [false]);
    let (_, caught, _) = outcome(&format!(
        "try {{ for await (const x of {list}) {{}} }} catch {{}}"
    ));
    assert_eq!(caught, [true]);
    let (kinds, ..) = outcome(&format!(
        "for await (const x of {list}) db.insert(1); bus.emit(1)"
    ));
    assert!(kinds.contains(&"db.write".into()) && !kinds.contains(&"event".into()));
    let (kinds, ..) = outcome("for await (const x of [Promise.reject(1), 2]) db.insert(1)");
    assert_eq!(kinds, ["error"]);
}

#[test]
fn a_throw_before_an_executor_settles_rejects() {
    let certain = |executor: &str| {
        let code = format!(
            "export async function run(j, u){{ try {{ await new Promise((ok) => {{ {executor} }}).then(() => bus.emit(1)) }} catch {{}} }}"
        );
        steps(&code, "retry").0["sequence"]["items"][0]["certain"].clone()
    };
    assert_eq!(certain("JSON.parse(j); ok()"), false);
    assert_eq!(certain("JSON.parse(j); [1].forEach(() => ok())"), false);
    assert_eq!(certain("ok(); JSON.parse(j)"), true);
}

#[test]
fn callbacks_of_a_stored_promise_run_later() {
    let (kinds, _, left) =
        outcome("const p = Promise.resolve().then(() => { throw Error() }); db.insert(1); await p");
    assert_eq!(kinds, ["db.write", "error"]);
    assert!(left.contains("db.write"), "{left}");
    let (kinds, ..) =
        outcome("const p = Promise.resolve().then(() => bus.emit(1)); db.insert(1); await p");
    assert_eq!(kinds, ["db.write", "event"]);
    // The platform calls the method of such an object later as well.
    let (kinds, ..) = outcome("Promise.resolve({ then(ok){ bus.emit(1); ok() } }); db.insert(1)");
    assert_eq!(kinds, ["db.write", "event"]);
}

#[test]
fn a_handler_counts_where_it_is_installed() {
    let caught = |body: &str| outcome(&format!("const p = Promise.reject(1); {body}")).1[0];
    assert!(caught("p.catch(() => {})"));
    assert!(!caught("if (flag) p.catch(() => {})"));
    assert!(!caught("for (const x of flag) p.catch(() => {})"));
    assert!(!caught("p.catch(flag ? () => {} : undefined)"));
}

#[test]
fn a_helper_handles_the_promise_of_its_caller() {
    let caught = |body: &str| {
        let code = format!(
            "function recover(p){{ return p.catch(() => 0) }}\nasync function wait(p){{ await p }}\nfunction maybe(p, x){{ if (x) p.catch(() => {{}}) }}\nexport async function run(flag){{ const p = Promise.reject(1); {body} }}"
        );
        let (v, _) = steps(&code, "retry");
        let rows = v["sequence"]["items"].as_array().unwrap().clone();
        rows.iter().find(|r| r["kind"] == "error").unwrap()["caught"] == true
    };
    assert!(caught("await recover(p)"));
    assert!(!caught("await wait(p)"));
    assert!(caught("try { await wait(p) } catch {}"));
    assert!(caught("await wait(p).catch(() => {})"));
    assert!(!caught("maybe(p, flag)"));
}

#[test]
fn a_possible_settlement_does_not_hide_the_next_one() {
    let (kinds, caught, _) =
        outcome("await new Promise((ok, no) => { if (flag) ok(1); no(2) }); db.insert(1)");
    assert_eq!((kinds[0].as_str(), &caught[..]), ("error", &[false][..]));
    let (kinds, ..) = outcome("await new Promise((ok, no) => { ok(1); no(2) }); db.insert(1)");
    assert_eq!(kinds, ["db.write"]);
}
