//! The divergence check on synthetic executions: each fact the chain records,
//! compared one at a time.
//!
//! `test_onchain_replay.rs` drives the check through the real VM on pinned
//! mainnet bundles. Here the execution is built by hand, so every fact can be
//! made to agree or disagree on its own, and the verdict's status, cause,
//! failing fact and detail are checked for each. The detail is part of
//! `verdicts.jsonl`, so it is checked for what it names (the account, the
//! line, the byte), not for its exact wording.

use base64::Engine as _;
use codetracer_solana_recorder::onchain::engine::TxExecution;
use codetracer_solana_recorder::onchain::oracle::{self, Cause, ORACLE, Status, Verdict};
use serde_json::{Value, json};
use solana_account::Account;
use solana_transaction_error::TransactionError;

const KEYS: [&str; 3] = ["Payer111", "Token222", "Program333"];

fn lamports(n: u64) -> Option<Account> {
    Some(Account {
        lamports: n,
        ..Account::default()
    })
}

/// An SPL Token account: the amount is bytes 64..72 of its data.
fn token(n: u64, amount: u64) -> Option<Account> {
    let mut data = vec![0u8; 165];
    data[64..72].copy_from_slice(&amount.to_le_bytes());
    Some(Account {
        lamports: n,
        data,
        ..Account::default()
    })
}

/// A replay that agrees with [`meta`] on every fact.
fn exec() -> TxExecution {
    TxExecution {
        signature: "sig".into(),
        slot: 7,
        error: None,
        logs: vec![
            "Program Program333 invoke [1]".into(),
            "Program log: hello".into(),
            "Program Program333 success".into(),
        ],
        compute_units_consumed: 1234,
        fee: 5000,
        return_data: Some(("Program333".into(), vec![7, 8, 9])),
        inner_instructions: vec![vec![(1, vec![0, 1], vec![3, 1, 4, 1], 2)]],
        instructions: vec![],
        account_keys: KEYS.iter().map(|k| k.to_string()).collect(),
        pre_accounts: vec![lamports(10_000), token(2_000, 100), lamports(1)],
        post_accounts: vec![lamports(5_000), token(2_000, 150), lamports(1)],
        block_time: None,
        bundle: None,
    }
}

/// The chain's record of the transaction [`exec`] replays.
fn meta() -> Value {
    json!({
        "err": null,
        "preBalances": [10_000, 2_000, 1],
        "postBalances": [5_000, 2_000, 1],
        "preTokenBalances": [{"accountIndex": 1, "uiTokenAmount": {"amount": "100"}}],
        "postTokenBalances": [{"accountIndex": 1, "uiTokenAmount": {"amount": "150"}}],
        "computeUnitsConsumed": 1234,
        "fee": 5000,
        "logMessages": [
            "Program Program333 invoke [1]",
            "Program log: hello",
            "Program Program333 success"
        ],
        "innerInstructions": [{
            "index": 0,
            "instructions": [{
                "programIdIndex": 1,
                "accounts": [0, 1],
                "data": bs58::encode([3u8, 1, 4, 1]).into_string(),
                "stackHeight": 2
            }]
        }],
        "returnData": {
            "programId": "Program333",
            "data": [base64::engine::general_purpose::STANDARD.encode([7u8, 8, 9]), "base64"]
        }
    })
}

const ALL_FACTS: [&str; 10] = [
    "preBalances",
    "preTokenBalances",
    "err",
    "computeUnitsConsumed",
    "fee",
    "logMessages",
    "postBalances",
    "postTokenBalances",
    "innerInstructions",
    "returnData",
];

fn failed(v: &Verdict) -> Vec<&'static str> {
    v.facts
        .iter()
        .filter(|f| !f.matched)
        .map(|f| f.name)
        .collect()
}

fn detail(v: &Verdict, name: &str) -> String {
    v.facts
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("{name} was compared"))
        .detail
        .clone()
        .unwrap_or_else(|| panic!("{name} carries a detail"))
}

/// The check, asserting it failed on exactly `fact`, from `cause`.
fn divergent_on(exec: &TxExecution, meta: &Value, fact: &str, cause: Cause) -> Verdict {
    let v = oracle::check(exec, Some(meta));
    assert_eq!(v.status, Status::Divergent, "{fact}: {:?}", v.facts);
    assert_eq!(v.cause, Some(cause), "{fact}");
    assert_eq!(failed(&v), [fact]);
    v
}

#[test]
fn test_a_replay_agreeing_on_every_fact_matches() {
    let v = oracle::check(&exec(), Some(&meta()));
    assert_eq!(v.status, Status::Match, "{:?}", v.facts);
    assert_eq!(v.cause, None);
    assert_eq!(v.oracle, ORACLE);
    assert_eq!(
        v.facts.iter().map(|f| f.name).collect::<Vec<_>>(),
        ALL_FACTS
    );
    assert!(v.facts.iter().all(|f| f.matched && f.detail.is_none()));
    assert!(v.not_compared.is_empty());
}

#[test]
fn test_no_record_or_a_malformed_record_is_unchecked() {
    for meta in [
        None,
        Some(json!(null)),
        Some(json!([])),
        Some(json!("meta")),
    ] {
        let v = oracle::check(&exec(), meta.as_ref());
        assert_eq!(v.status, Status::Unchecked, "{meta:?}");
        assert_eq!(v.cause, None);
        assert!(v.facts.is_empty());
        assert_eq!(v.not_compared, ["meta"]);
    }
}

#[test]
fn test_an_empty_record_is_unchecked() {
    // `{}` is a record that carries no fact. A missing `err` does not say the
    // transaction succeeded, nor a missing `returnData` that it set none, so
    // nothing is compared, whatever the replay did: succeeded without return
    // data, failed, or set some.
    let mut quiet = exec();
    quiet.return_data = None;
    let mut erred = exec();
    erred.error = Some(TransactionError::AccountInUse);
    for e in [quiet, erred, exec()] {
        let v = oracle::check(&e, Some(&json!({})));
        assert_eq!(v.status, Status::Unchecked, "{:?}", v.facts);
        assert_eq!(v.cause, None);
        assert!(v.facts.is_empty(), "{:?}", v.facts);
        assert_eq!(v.not_compared, ALL_FACTS);
    }

    // A record lacking only `err` is compared on the rest, and lists the
    // result as not compared instead of reading its absence as success.
    let mut m = meta();
    m.as_object_mut().unwrap().remove("err");
    let mut e = exec();
    e.error = Some(TransactionError::AccountInUse);
    let v = oracle::check(&e, Some(&m));
    assert_eq!(v.not_compared, ["err"], "{:?}", v.facts);
    assert!(v.facts.iter().all(|f| f.name != "err"), "err compared");
    assert_eq!(v.status, Status::Match, "{:?}", v.facts);
}

#[test]
fn test_each_execution_fact_alone_makes_an_execution_divergence() {
    let m = meta();
    let mut cases: Vec<(&str, TxExecution)> = Vec::new();

    let mut e = exec();
    e.error = Some(TransactionError::AccountInUse);
    cases.push(("err", e));
    let mut e = exec();
    e.compute_units_consumed += 1;
    cases.push(("computeUnitsConsumed", e));
    let mut e = exec();
    e.fee -= 1;
    cases.push(("fee", e));
    let mut e = exec();
    e.logs[1] = "Program log: goodbye".into();
    cases.push(("logMessages", e));
    let mut e = exec();
    e.post_accounts[2] = lamports(2);
    cases.push(("postBalances", e));
    let mut e = exec();
    e.post_accounts[1] = token(2_000, 149);
    cases.push(("postTokenBalances", e));
    let mut e = exec();
    e.inner_instructions[0][0].2[3] = 9;
    cases.push(("innerInstructions", e));
    let mut e = exec();
    e.return_data = Some(("Program333".into(), vec![7, 8]));
    cases.push(("returnData", e));

    for (fact, e) in &cases {
        let v = divergent_on(e, &m, fact, Cause::Execution);
        assert!(!detail(&v, fact).is_empty());
    }
}

#[test]
fn test_a_wrong_starting_state_is_a_prestate_divergence() {
    let m = meta();
    let mut e = exec();
    e.pre_accounts[0] = lamports(9_999);
    divergent_on(&e, &m, "preBalances", Cause::Prestate);

    let mut e = exec();
    e.pre_accounts[1] = token(2_000, 99);
    divergent_on(&e, &m, "preTokenBalances", Cause::Prestate);

    // A replay that started wrong and then also ended wrong is still a
    // prestate finding: the execution difference follows from the start.
    let mut e = exec();
    e.pre_accounts[0] = lamports(9_999);
    e.post_accounts[0] = lamports(4_999);
    e.fee += 1;
    let v = oracle::check(&e, Some(&m));
    assert_eq!(v.status, Status::Divergent);
    assert_eq!(v.cause, Some(Cause::Prestate));
    assert_eq!(failed(&v), ["preBalances", "fee", "postBalances"]);
}

#[test]
fn test_facts_the_record_lacks_are_listed_not_compared() {
    let optional = [
        "preBalances",
        "preTokenBalances",
        "computeUnitsConsumed",
        "fee",
        "logMessages",
        "postBalances",
        "postTokenBalances",
        "innerInstructions",
    ];
    for name in optional {
        let mut m = meta();
        m.as_object_mut().unwrap().remove(name);
        let v = oracle::check(&exec(), Some(&m));
        assert_eq!(v.not_compared, [name]);
        assert!(v.facts.iter().all(|f| f.name != name), "{name} compared");
        assert_eq!(v.status, Status::Match, "{name}");
    }

    // A fact the record lacks cannot hide a disagreement elsewhere, nor
    // does it make one: an absent fee is not compared against the replay's.
    let mut m = meta();
    m.as_object_mut().unwrap().remove("fee");
    let mut e = exec();
    e.fee = 0;
    assert_eq!(oracle::check(&e, Some(&m)).status, Status::Match);
    e.compute_units_consumed = 0;
    divergent_on(&e, &m, "computeUnitsConsumed", Cause::Execution);

    // A member of the wrong shape is not a fact either.
    let mut m = meta();
    m["computeUnitsConsumed"] = json!("1234");
    m["preBalances"] = json!([10_000, "2000", 1]);
    let v = oracle::check(&exec(), Some(&m));
    assert_eq!(v.not_compared, ["preBalances", "computeUnitsConsumed"]);
}

#[test]
fn test_balances_name_the_first_differing_account() {
    let m = meta();
    let mut e = exec();
    e.post_accounts[1] = token(2_001, 150);
    e.post_accounts[2] = lamports(3);
    let v = divergent_on(&e, &m, "postBalances", Cause::Execution);
    let d = detail(&v, "postBalances");
    assert!(d.contains("account 1"), "{d}");
    assert!(d.contains(KEYS[1]), "{d}");
    assert!(d.contains("2000") && d.contains("2001"), "{d}");

    // A replay holding a different number of accounts says so.
    let mut e = exec();
    e.pre_accounts.push(lamports(0));
    let v = divergent_on(&e, &m, "preBalances", Cause::Prestate);
    let d = detail(&v, "preBalances");
    assert!(d.contains("3 balances") && d.contains("replay 4"), "{d}");
}

#[test]
fn test_an_account_the_replay_lacks_has_zero_lamports() {
    let mut m = meta();
    m["postBalances"] = json!([5_000, 2_000, 0]);
    let mut e = exec();
    e.post_accounts[2] = None;
    assert_eq!(oracle::check(&e, Some(&m)).status, Status::Match);

    m["postBalances"] = json!([5_000, 2_000, 1]);
    divergent_on(&e, &m, "postBalances", Cause::Execution);
}

#[test]
fn test_token_balances_compare_the_amount_field() {
    // Only bytes 64..72 are the amount: the rest of the data may differ.
    let mut e = exec();
    if let Some(a) = e.post_accounts[1].as_mut() {
        a.data[0] = 0xff;
        a.data[72] = 0xff;
    }
    assert_eq!(oracle::check(&e, Some(&meta())).status, Status::Match);

    // Each amount byte counts, the last one included.
    let mut e = exec();
    if let Some(a) = e.post_accounts[1].as_mut() {
        a.data[71] = 1;
    }
    divergent_on(&e, &meta(), "postTokenBalances", Cause::Execution);

    // An account too short to hold an amount, or missing, has none.
    for short in [
        Some(Account {
            lamports: 2_000,
            data: vec![0; 71],
            ..Account::default()
        }),
        None,
    ] {
        let mut e = exec();
        e.post_accounts[1] = short;
        let mut m = meta();
        m["postBalances"] = json!([
            5_000,
            e.post_accounts[1].as_ref().map_or(0, |a| a.lamports),
            1
        ]);
        let v = divergent_on(&e, &m, "postTokenBalances", Cause::Execution);
        let d = detail(&v, "postTokenBalances");
        assert!(d.contains("account 1") && d.contains("150"), "{d}");
    }

    // An entry without an index cannot be compared, so it fails.
    let mut m = meta();
    m["postTokenBalances"] = json!([{"uiTokenAmount": {"amount": "150"}}]);
    divergent_on(&exec(), &m, "postTokenBalances", Cause::Execution);

    // An empty list is a comparison with nothing to disagree.
    let mut m = meta();
    m["postTokenBalances"] = json!([]);
    let v = oracle::check(&exec(), Some(&m));
    assert_eq!(v.status, Status::Match);
    assert!(v.not_compared.is_empty());
}

#[test]
fn test_the_error_is_compared_in_the_chains_encoding() {
    let mut m = meta();
    m["err"] = json!("AccountInUse");
    let mut e = exec();
    e.error = Some(TransactionError::AccountInUse);
    assert_eq!(oracle::check(&e, Some(&m)).status, Status::Match);

    // The chain failed, the replay succeeded.
    let v = divergent_on(&exec(), &m, "err", Cause::Execution);
    assert!(detail(&v, "err").contains("AccountInUse"));

    // Both failed, differently.
    e.error = Some(TransactionError::InsufficientFundsForFee);
    let v = divergent_on(&e, &m, "err", Cause::Execution);
    let d = detail(&v, "err");
    assert!(
        d.contains("AccountInUse") && d.contains("InsufficientFundsForFee"),
        "{d}"
    );
}

#[test]
fn test_a_truncated_log_is_compared_up_to_the_truncation() {
    let mut m = meta();
    m["logMessages"] = json!([
        "Program Program333 invoke [1]",
        "Program log: hello",
        "Log truncated"
    ]);
    // The replay's full log agrees with the part the chain kept...
    assert_eq!(oracle::check(&exec(), Some(&m)).status, Status::Match);
    // ...as does a log of exactly the kept lines...
    let mut e = exec();
    e.logs.truncate(2);
    assert_eq!(oracle::check(&e, Some(&m)).status, Status::Match);
    // ...but not one shorter than what the chain kept,
    e.logs.truncate(1);
    divergent_on(&e, &m, "logMessages", Cause::Execution);
    // nor one that differs before the truncation.
    let mut e = exec();
    e.logs[1] = "Program log: hullo".into();
    let v = divergent_on(&e, &m, "logMessages", Cause::Execution);
    let d = detail(&v, "logMessages");
    assert!(d.contains("line 1") && d.contains("hullo"), "{d}");

    // Without a truncation the logs must agree in full: an extra line fails,
    // and the detail points past the shared prefix.
    let mut e = exec();
    e.logs.push("Program log: extra".into());
    let v = divergent_on(&e, &meta(), "logMessages", Cause::Execution);
    let d = detail(&v, "logMessages");
    assert!(d.contains("line 3") && d.contains("extra"), "{d}");
}

#[test]
fn test_return_data_is_compared_by_program_and_bytes() {
    // The cluster omits returnData when none was set.
    let mut m = meta();
    m.as_object_mut().unwrap().remove("returnData");
    let mut e = exec();
    e.return_data = None;
    let v = oracle::check(&e, Some(&m));
    assert_eq!(v.status, Status::Match);
    assert!(
        v.facts
            .iter()
            .any(|f| f.name == "returnData" && f.matched && f.detail.is_none())
    );
    // A replay that set some where the chain recorded none diverges.
    let v = divergent_on(&exec(), &m, "returnData", Cause::Execution);
    assert!(detail(&v, "returnData").contains("none"));

    // The chain recorded some: a replay with none, from another program, or
    // with other bytes diverges.
    let m = meta();
    for rd in [
        None,
        Some(("Other444".to_string(), vec![7, 8, 9])),
        Some(("Program333".to_string(), vec![7, 8, 10])),
    ] {
        let mut e = exec();
        e.return_data = rd;
        divergent_on(&e, &m, "returnData", Cause::Execution);
    }
}

fn inner(groups: Value) -> Value {
    let mut m = meta();
    m["innerInstructions"] = groups;
    m
}

fn ix(pid: u8, accounts: &[u8], data: &[u8], height: Option<u8>) -> Value {
    let mut v = json!({
        "programIdIndex": pid,
        "accounts": accounts,
        "data": bs58::encode(data).into_string(),
    });
    if let Some(h) = height {
        v["stackHeight"] = json!(h);
    }
    v
}

#[test]
fn test_inner_instructions_are_placed_under_their_top_level_index() {
    // The replay lists every top-level slot; the chain only those with inner
    // instructions, by index.
    let mut e = exec();
    e.inner_instructions = vec![vec![], vec![(1, vec![0, 1], vec![3, 1, 4, 1], 2)]];
    let at = |i: u64| {
        inner(json!([{"index": i, "instructions": [ix(1, &[0, 1], &[3, 1, 4, 1], Some(2))]}]))
    };
    assert_eq!(oracle::check(&e, Some(&at(1))).status, Status::Match);
    let v = divergent_on(&e, &at(0), "innerInstructions", Cause::Execution);
    let d = detail(&v, "innerInstructions");
    assert!(d.contains("top-level 0") && d.contains("under 1"), "{d}");

    // No inner instructions on either side agrees.
    e.inner_instructions = vec![vec![], vec![]];
    assert_eq!(
        oracle::check(&e, Some(&inner(json!([])))).status,
        Status::Match
    );
    // Some on one side only does not.
    let v = divergent_on(&e, &at(1), "innerInstructions", Cause::Execution);
    let d = detail(&v, "innerInstructions");
    assert!(
        d.contains("under 1 top-level") && d.contains("replay 0"),
        "{d}"
    );
    let v = divergent_on(
        &exec(),
        &inner(json!([])),
        "innerInstructions",
        Cause::Execution,
    );
    let d = detail(&v, "innerInstructions");
    assert!(
        d.contains("under 0 top-level") && d.contains("replay 1"),
        "{d}"
    );

    // A different number of inner instructions under the same slot.
    let two = inner(json!([{"index": 0, "instructions": [
        ix(1, &[0, 1], &[3, 1, 4, 1], Some(2)),
        ix(1, &[0, 1], &[3, 1, 4, 1], Some(2)),
    ]}]));
    let v = divergent_on(&exec(), &two, "innerInstructions", Cause::Execution);
    let d = detail(&v, "innerInstructions");
    assert!(d.contains("chain 2 inner") && d.contains("replay 1"), "{d}");

    // A group without an index or a list is malformed, and fails.
    for bad in [json!([{"instructions": []}]), json!([{"index": 0}])] {
        divergent_on(&exec(), &inner(bad), "innerInstructions", Cause::Execution);
    }
}

#[test]
fn test_an_inner_instruction_difference_names_the_differing_part() {
    let one = |v: Value| inner(json!([{"index": 0, "instructions": [v]}]));
    let check = |v: Value, part: &[&str]| {
        let v = divergent_on(&exec(), &one(v), "innerInstructions", Cause::Execution);
        let d = detail(&v, "innerInstructions");
        assert!(d.contains("top-level 0, inner 0"), "{d}");
        for p in part {
            assert!(d.contains(p), "{d} lacks {p}");
        }
    };
    check(
        ix(2, &[0, 1], &[3, 1, 4, 1], Some(2)),
        &["program index", "Some(2)"],
    );
    check(
        ix(1, &[1, 0], &[3, 1, 4, 1], Some(2)),
        &["accounts", "[1, 0]"],
    );
    check(ix(1, &[0, 1], &[3, 1, 5, 1], Some(2)), &["byte 2", "05"]);
    check(
        ix(1, &[0, 1], &[3, 1, 4], Some(2)),
        &["data length", "chain 3", "replay 4"],
    );
    check(
        ix(1, &[0, 1], &[3, 1, 4, 1], Some(3)),
        &["stack height", "Some(3)"],
    );

    // The chain's record need not carry a stack height; then it is not
    // compared.
    assert_eq!(
        oracle::check(&exec(), Some(&one(ix(1, &[0, 1], &[3, 1, 4, 1], None)))).status,
        Status::Match
    );
}

#[test]
fn test_a_verdict_serializes_as_a_verdicts_jsonl_record() {
    let mut e = exec();
    e.fee += 1;
    let v = serde_json::to_value(oracle::check(&e, Some(&meta()))).unwrap();
    assert_eq!(v["status"], "divergent");
    assert_eq!(v["cause"], "execution");
    assert_eq!(v["oracle"], ORACLE);
    let fee = v["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "fee")
        .unwrap();
    assert_eq!(fee["matched"], false);
    assert!(fee["detail"].as_str().is_some());

    let v = serde_json::to_value(oracle::check(&exec(), Some(&meta()))).unwrap();
    assert_eq!(v["status"], "match");
    assert!(v.get("cause").is_none());
    assert!(v["facts"][0].get("detail").is_none());
    assert_eq!(v["notCompared"], json!([]));

    let v = serde_json::to_value(oracle::check(&exec(), None)).unwrap();
    assert_eq!(v["status"], "unchecked");
    assert_eq!(v["notCompared"], json!(["meta"]));
}
