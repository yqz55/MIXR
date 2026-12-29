use super::{
    plan::{Change, mark_live},
    registry::*,
    service::{Membership, dispatch},
};
use serde_json::{Value, from_value, json};
use std::fs;
use tempfile::TempDir;

fn sandbox() -> TempDir {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/tests");
    fs::create_dir_all(&dir).unwrap();
    tempfile::tempdir_in(dir).unwrap()
}
fn id(n: u8) -> String {
    format!("{n:02X}").repeat(32)
}
fn fixture() -> (Registry, String, String, String) {
    let mut r = Registry::default();
    let tick = r.issue(None, 1, 1).unwrap().0;
    let fp = id(10);
    let key = id(11);
    let addr = r.join(&fp, "office", &tick, Some(&key), 10).unwrap();
    (r, fp, key, addr)
}
#[test]
fn ticket_binding_revocation_and_expiration() {
    let mut r = Registry::default();
    let address = "10.77.84.2";
    let (ticket, deadline) = r.issue(Some(address), 1, 1).unwrap();
    assert!(r.join(&id(1), "x", &ticket, None, deadline).is_err());
    assert_eq!(r.join(&id(1), "x", &ticket, None, 1).unwrap(), address);
    assert_eq!(
        r.join(&id(1), "x", &ticket, None, deadline + 1).unwrap(),
        address
    );
    assert!(r.join(&id(2), "x", &ticket, None, 2).is_err());
    r.revoke(address).unwrap();
    assert!(r.roster(&id(1)).is_err());
    let token = r.issue(None, 2, 1).unwrap().0;
    assert!(r.join(&id(1), "revoked", &token, Some(&id(2)), 2).is_err());
}
#[test]
fn imported_package_requires_an_explicit_consistent_grant() -> anyhow::Result<()> {
    let ticket = "A".repeat(43);
    let key = format!("package:{}", mixr_auth::digest(ticket.as_bytes()));
    for (grant, accepted) in [
        (json!({"Permanent":true,"Deadline":0}), true),
        (json!({"Permanent":true,"Deadline":11}), false),
        (json!({"Deadline":11}), true),
        (json!({"Deadline":10}), false),
        (json!({"Deadline":0}), false),
        (json!({}), false),
    ] {
        let mut r: Registry = from_value(json!({(key.clone()):grant}))?;
        assert_eq!(
            r.join(&id(1), "work", &ticket, Some(&id(2)), 10).is_ok(),
            accepted
        );
    }
    Ok(())
}
#[test]
fn join_renewal_and_private_roster() {
    let (mut r, fp, key, address) = fixture();
    assert_eq!(r.join(&fp, "office", "", Some(&key), 20).unwrap(), address);
    let tick = r.issue(None, 1, 1).unwrap().0;
    assert!(r.join(&key, "service", &tick, Some(&id(3)), 30).is_err());
    assert!(r.join(&id(4), "x", &tick, Some(&key), 30).is_err());
    r.join(&id(4), "x", &tick, Some(&id(5)), 30).unwrap();
    let req = "1".repeat(32);
    let leased = r.lease(&key, &req, true, 40).unwrap();
    assert_ne!(leased, address);
    assert_eq!(r.lease(&key, &req, true, 41).unwrap(), leased);
    assert_eq!(r.0[&address].deadline, 160);
    assert!(r.roster(&key).is_err());
    assert!(r.lease(&fp, &req, true, 42).is_err());
    let rows = r.roster(&fp).unwrap();
    for v in rows.as_array().unwrap() {
        assert_eq!(v.get("AddressMode").is_some(), v["Fingerprint"] == fp);
        assert!(v.get("LeaseKey").is_none());
    }
}
#[test]
fn address_cas_conflict_and_retry() {
    let (mut r, fp, key, addr) = fixture();
    let next = if addr == "10.77.84.2" {
        "10.77.84.3"
    } else {
        "10.77.84.2"
    };
    let req = json!({"Expected":addr,"ExpectedMode":"auto","ExpectedChange":"","Change":"A".repeat(32),"Address":next,"Mode":"static"});
    assert!(
        r.set_address(&key, from_value(req.clone()).unwrap(), 20)
            .is_err()
    );
    let v = r
        .set_address(&fp, from_value(req.clone()).unwrap(), 20)
        .unwrap();
    assert_eq!(v["Address"], next);
    assert_eq!(
        r.set_address(&fp, from_value(req.clone()).unwrap(), 21)
            .unwrap(),
        v
    );
    let mut stale = req;
    stale["Change"] = json!("B".repeat(32));
    assert!(matches!(
        r.set_address(&fp, from_value(stale).unwrap(), 22),
        Err(Error::Conflict)
    ));
    assert_eq!(r.lease(&key, &"3".repeat(32), true, 30).unwrap(), next);
    let undo = json!({"Expected":next,"ExpectedMode":"static","ExpectedChange":"A".repeat(32),"Change":"C".repeat(32),"Address":addr,"Mode":"auto"});
    assert_eq!(
        r.set_address(&fp, from_value(undo).unwrap(), 40).unwrap()["Address"],
        addr
    );
}

fn change(r: &Registry, id: &str, prefix: &str, host: u8) -> Change {
    from_value(json!({"Expected":r.view(20)["Expected"],"Action":"apply","Prefix":prefix,"Members":[{"ID":id,"Host":host,"Managed":false}]})).unwrap()
}
#[test]
fn confirm_plan_sync_rollback() {
    let (mut r, fp, key, addr) = fixture();
    let host = if addr == "10.77.84.2" { 3 } else { 2 };
    let c = change(&r, &fp, DEFAULT_PREFIX, host);
    assert!(r.change(&fp, c.clone(), 20).is_err());
    r.set_operator(&fp).unwrap();
    let preview = r.change(&fp, c, 20).unwrap()["Preview"].clone();
    assert_eq!(preview["Members"][0]["Managed"], true);
    let ready = r
        .change(&fp, from_value(preview.clone()).unwrap(), 21)
        .unwrap();
    assert_eq!(ready["Revision"], 1);
    assert_eq!(
        r.change(&fp, from_value(preview).unwrap(), 22).unwrap(),
        ready
    );
    let new = ready["Members"][0]["Current"].clone();
    let sync = json!({"Applied":new,"Issue":""});
    assert!(r.sync(&fp, from_value(sync.clone()).unwrap()).is_err());
    assert_eq!(
        r.sync(&key, from_value(sync).unwrap()).unwrap()["Pending"],
        false
    );
    let undo: Change =
        from_value(json!({"Action":"rollback","Expected":r.view(24)["Expected"]})).unwrap();
    let preview = r.change(&fp, undo, 24).unwrap()["Preview"].clone();
    let restored = r.change(&fp, from_value(preview).unwrap(), 25).unwrap();
    assert_eq!(restored["Members"][0]["Current"], addr);
    assert_eq!(restored["Members"][0]["Mode"], "auto");
    r.verify().unwrap();
}
#[test]
fn relay_gates_prefix_commit_and_expiry() {
    let (mut r, fp, _, addr) = fixture();
    r.set_operator(&fp).unwrap();
    let target = ["10.231.123", "172.26.251", "192.168.253"]
        .into_iter()
        .find(|v| mixr_auth::available(v))
        .expect("free test prefix");
    let c = change(&r, &fp, target, 2);
    assert!(matches!(
        r.change(&fp, c.clone(), 20),
        Err(Error::NotPrepared)
    ));
    r.0.get_mut(&addr).unwrap().planner = true;
    mark_live(DEFAULT_PREFIX.into(), 20);
    let preview = r.change(&fp, change(&r, &fp, target, 2), 21).unwrap()["Preview"].clone();
    r.change(&fp, from_value(preview).unwrap(), 22).unwrap();
    assert_eq!(r.relay(DEFAULT_PREFIX, 23), target);
    assert_eq!(r.prefix(), DEFAULT_PREFIX);
    let mut expired: Registry = from_value(serde_json::to_value(&r).unwrap()).unwrap();
    assert_eq!(expired.relay(target, 120), DEFAULT_PREFIX);
    assert_eq!(r.relay(target, 24), target);
    assert_eq!(r.prefix(), target);
    assert_eq!(r.view(25)["Revision"], 1);
    r.verify().unwrap();
}
#[test]
fn invalid_write_rolls_back_and_concurrent_claim_has_one_winner() {
    let dir = sandbox();
    let ip = "10.77.84.2";
    let results =
        std::thread::scope(|scope| {
            let mut workers = vec![];
            for _ in 0..6 {
                workers.push(scope.spawn(|| {
                    transaction(dir.path(), true, false, |r, at| r.issue(Some(ip), 1, at))
                }));
            }
            workers
                .into_iter()
                .filter_map(|w| w.join().unwrap().ok())
                .count()
        });
    assert_eq!(results, 1);
    let path = dir.path().join("slots.json");
    let before = fs::read(&path).unwrap();
    let outcome = transaction(dir.path(), true, false, |r, _| {
        r.0.get_mut(ip).unwrap().address = "1.2.3.4".into();
        Ok(())
    });
    assert!(outcome.is_err());
    assert_eq!(before, fs::read(path).unwrap());
}
#[test]
fn endpoint_contract() {
    let dir = sandbox();
    let tick = transaction(dir.path(), true, false, |r, at| r.issue(None, 1, at))
        .unwrap()
        .0;
    let net = Membership {
        network: "test".into(),
        secret: "x".repeat(32),
        server: mixr_auth::RELAY.into(),
    };
    let call = |n, method: &str, path: &str, body: Value| {
        dispatch(
            dir.path(),
            &net,
            &id(n),
            method,
            path,
            &serde_json::to_vec(&body).unwrap(),
        )
    };
    let enrollment = call(
        1,
        "POST",
        "/v1/join",
        json!({"Name":"work","LeaseKey":id(2),"Ticket":tick,"Planner":true}),
    )
    .unwrap();
    assert_eq!(enrollment["Membership"]["network"], "test");
    assert_eq!(enrollment["Membership"]["server"], mixr_auth::RELAY);
    assert_ne!(mixr_auth::AUTHORITY, mixr_auth::RELAY);
    assert_eq!(
        call(1, "GET", "/v1/roster", Value::Null).unwrap()[0]["Name"],
        "work"
    );
    assert!(call(2, "GET", "/v1/roster", Value::Null).is_err());
    assert!(call(1, "POST", "/v1/lease", json!({"Instance":"1".repeat(32)})).is_err());
    assert!(call(2, "POST", "/v1/lease", json!({"Instance":"1".repeat(32)})).is_ok());
    assert!(call(1, "POST", "/v1/address", json!({"Other":true})).is_err());
}
#[test]
fn legacy_slots_roundtrip_lease_retry_and_grace() -> anyhow::Result<()> {
    // Go encoding/json omits empty application fields and keeps TicketHash and Deadline.
    let dir = sandbox();
    let path = dir.path().join("slots.json");
    let owner = id(1);
    let key = id(2);
    let fixed = id(3);
    let fixed_key = id(4);
    let legacy = json!({
        "10.77.84.10":{"Address":"10.77.84.10","Name":"旧设备","Fingerprint":owner,
            "TicketHash":"","Deadline":0,"LeaseKey":key,"LastRequest":"a".repeat(32),"Planner":true,"Applied":"10.77.84.10","AddressMode":"auto"},
        "10.77.84.11":{"Address":"10.77.84.11","Name":"Fixed","Fingerprint":fixed,
            "TicketHash":"","Deadline":0,"LeaseKey":fixed_key,"FixedAddress":true,"LastChange":"b".repeat(32)},
        "network-plan:v1":{"Address":"","Name":"","Fingerprint":"","TicketHash":"","Deadline":0,
            "Plan":{"Operator":owner,"Revision":5,"Prefix":"10.77.84","Pending":null,"Receipt":"",
                "Previous":{"Prefix":"10.77.84","Members":[{"ID":owner,"Host":9,"Managed":false},{"ID":fixed,"Host":11,"Managed":false}],"Fixed":{(owner.clone()):false,(fixed.clone()):true}}}},
        (format!("revoked:{}",id(6))):{"Address":"","Name":"","Fingerprint":"","TicketHash":"","Deadline":0}
    });
    fs::write(&path, serde_json::to_vec(&legacy)?)?;
    let next = transaction(dir.path(), true, false, |r, at| {
        r.operator(&owner)?;
        assert_eq!(r.view(at)["Revision"], 5);
        assert_eq!(r.lease(&key, &"a".repeat(32), true, at)?, "10.77.84.10");
        assert_eq!(
            r.lease(&fixed_key, &"b".repeat(32), true, at)?,
            "10.77.84.11"
        );
        let next = r.lease(&key, &"c".repeat(32), true, at)?;
        assert_ne!(next, "10.77.84.10");
        assert_eq!(r.0["10.77.84.10"].deadline, at + 120);
        assert!(r.issue(Some("10.77.84.10"), 1, at + 119).is_err());
        assert_eq!(r.0[&next].previous_address, "10.77.84.10");
        Ok(next)
    })?;
    transaction(dir.path(), false, false, |r, at| {
        assert_eq!(r.lease(&key, &"c".repeat(32), true, at)?, next);
        assert!(r.blocked(&id(6)));
        assert_eq!(r.view(at)["CanRollback"], true);
        assert_eq!(r.0[&next].extra["AddressMode"], "auto");
        Ok(())
    })?;
    Ok(())
}
