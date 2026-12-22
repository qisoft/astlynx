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
