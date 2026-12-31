//! No registry, real credentials, network, Windows services or elevation.
use super::*;
use serde_json::json;
const SID: &str = "S-1-5-21-100-200-300-1001";
fn record() -> Value {
    json!({"owner":SID,"application":r"C:\Users\Administrator\AppData\Local\Programs\MIXR\MIXR-test\","fingerprint":"test-binding"})
}
fn temp_stage(prep: Prepared, sys: &Path, home: &Path, approval: EnrollmentPlan) -> Result<Stage> {
    prep.stage_with(
        sys,
        approval,
        |stamp| backup::test_snapshot(sys, home, stamp).map(drop),
        |p| Ok(fs::create_dir_all(p)?),
        |_| Ok(()),
        |_| Ok(()),
    )
}
#[test]
fn server_empty_user_folders_require_real_consent_and_an_authorized_package() -> Result<()> {
    let root = crate::test_dir()?;
    let sys = root.path().join("system");
    let home = root.path().join("MIXR-Rust");
    fs::create_dir(&sys)?;
    let old = record();
    let node =
        json!({"address":"10.77.84.2/24","network":"original","leaseCert":"never-use-as-a-device"});
    let inspect = || resolve(&home, Some(&old), Some(&node), SID);
    let preflight = inspect()?;
    let plan = preflight.plan;
    assert!(plan.requires_confirmation());
    assert!(preflight.pair.is_none());
    assert!(!plan.registered());
    let payload = crate::package::Payload {
        files: Default::default(),
        maintenance: vec![],
        ticket: Default::default(),
        expires: None,
    };
    assert!(payload.validate(plan.registered()).is_err());
    assert!(temp_stage(preflight, &sys, &home, plan).is_err());
    assert_eq!(fs::read_dir(&sys)?.count(), 0);
    assert!(!home.exists());
    let approval = plan.confirmed();
    approval.authorize(inspect()?.plan)?;
    assert!(approval.unconfirmed().authorize(plan).is_err());
    assert!(resolve(&home, Some(&old), Some(&node), "another-account").is_err());
    let changed = json!({"address":"10.77.84.8/24"});
    assert!(
        approval
            .authorize(resolve(&home, Some(&old), Some(&changed), SID)?.plan)
            .is_err()
    );
    let fresh = resolve(&home, None, None, SID)?.plan;
    assert!(!fresh.requires_confirmation());
    assert!(fresh.authorize(plan).is_err());
    assert!(approval.authorize(fresh).is_err());

    // A failed snapshot never proceeds to key creation.
    let result = inspect()?.stage_with(
        &sys,
        approval,
        |_| bail!("simulated backup failure"),
        |_| panic!("must not prepare keys"),
        |_| panic!("must not seal"),
        |_| panic!("must not issue"),
    );
    assert!(result.is_err());
    assert_eq!(fs::read_dir(&sys)?.count(), 0);
    for p in [&home, &home.with_file_name("MIXR")] {
        fs::create_dir(p)?;
    }
    assert_eq!(plan, inspect()?.plan);
    fs::write(home.join(RECEIPT), b"orphan")?;
    assert!(approval.authorize(inspect()?.plan).is_err());
    fs::write(home.join(DEVICE), b"unreadable-certificate")?;
    assert!(inspect().is_err());
    Ok(())
}
#[test]
fn confirmed_replacement_preserves_system_record_rolls_back_and_reuses_pending_pair() -> Result<()>
{
    let root = crate::test_dir()?;
    let sys = root.path().join("system");
    let home = root.path().join("MIXR-Rust");
    fs::create_dir(&sys)?;
    fs::create_dir(&home)?;
    let old = record();
    let node = json!({"address":"10.77.84.2/24","network":"synthetic","secret":"x".repeat(40),"server":identity::LEGACY_RELAY});
    let original = serde_json::to_vec(&node)?;
    fs::write(sys.join("registration.json"), serde_json::to_vec(&old)?)?;
    fs::write(sys.join("node.json"), &original)?;
    fs::write(home.join(RECEIPT), b"orphaned old receipt")?;
    let inspect = || resolve(&home, Some(&old), Some(&node), SID);
    let approval = inspect()?.plan.confirmed();
    let attempt = temp_stage(inspect()?, &sys, &home, approval)?;
    let device = Identity::read(&attempt.path().join(DEVICE))?.fingerprint();
    let lease = Identity::read(&attempt.path().join(LEASE))?.fingerprint();
    assert_ne!(device, lease);
    let snapshot = sys.join("Backups").join(hex(&approval.stamp));
    let stored = fs::read(snapshot.join("system-node.json.dpapi"))?;
    assert_eq!(
        vault::protect(&stored, true, false)?.as_slice(),
        original.as_slice()
    );
    let pending = attempt.pending.clone().unwrap();
    let mut tx = Transaction::new();
    assert!(attempt.publish(&mut tx, &home).is_err()); // no server response
    assert_eq!(fs::read(home.join(RECEIPT))?, b"orphaned old receipt");
    drop(attempt); // interrupted after creating the pair
    let retry = temp_stage(inspect()?, &sys, &home, approval)?;
    assert_eq!(
        Identity::read(&retry.path().join(DEVICE))?.fingerprint(),
        device
    );
    assert_eq!(
        Identity::read(&retry.path().join(LEASE))?.fingerprint(),
        lease
    );
    let p = Profile {
        local_address: "10.77.84.12".into(),
        membership: Some(Membership {
            network: "test".into(),
            secret: "x".repeat(40),
            server: identity::RELAY.into(),
        }),
        ..Default::default()
    };
    vault::save(&retry.path().join(PROFILE), &p)?;
    vault::save(
        &retry.path().join(RECEIPT),
        &json!({"Fingerprint":device,"Registration":{"Address":p.local_address,"Membership":p.membership}}),
    )?;
    retry.publish(&mut tx, &home)?;
    assert_eq!(Identity::read(&home.join(DEVICE))?.fingerprint(), device);
    tx.rollback()?;
    assert_eq!(fs::read(home.join(RECEIPT))?, b"orphaned old receipt");
    assert!(!home.join(DEVICE).exists());
    assert!(pending.exists());
    approval.authorize(inspect()?.plan)?;
    let mut tx = Transaction::new();
    retry.publish(&mut tx, &home)?;
    drop(tx);
    retry.finish();
    assert!(!pending.exists());
    assert_eq!(fs::read(snapshot.join("system-node.json.dpapi"))?, stored);
    assert_eq!(fs::read(sys.join("node.json"))?, original);
    let updated = json!({"owner":SID,"application":r"C:\Program Files\MIXR","rustVersion":"0.5.4","fingerprint":device});
    let current = resolve(&home, Some(&updated), None, SID)?;
    assert!(current.plan.registered() && !current.plan.requires_confirmation());
    // Automatic exit can persist ordinary settings (and DPAPI changes the
    // ciphertext). Read the latest values, but never accept a new identity.
    let mut saved = p.clone();
    saved.dark_mode = !saved.dark_mode;
    vault::save(&home.join(PROFILE), &saved)?;
    let refreshed = resolve(&home, Some(&updated), None, SID)?;
    assert!(current.plan.authorize(refreshed.plan).is_err());
    let resumed = current.plan.handover(refreshed.plan)?;
    resumed.authorize(refreshed.plan)?;
    assert_eq!(refreshed.profile.dark_mode, saved.dark_mode);
    saved.block_incoming = !saved.block_incoming;
    vault::save(&home.join(PROFILE), &saved)?;
    assert!(
        resumed
            .handover(resolve(&home, Some(&updated), None, SID)?.plan)
            .is_err()
    );
    vault::save(&home.join(PROFILE), &p)?;
    // Missing receipt is recoverable when the verified identity itself survives.
    fs::remove_file(home.join(RECEIPT))?;
    let current = resolve(&home, Some(&updated), None, SID)?;
    assert!(current.plan.registered());
    assert!(resumed.handover(current.plan).is_err());
    assert!(!home.join(RECEIPT).exists()); // preflight never writes
    let cfg = identity::network_config_at(&home, &p)?;
    fs::remove_file(home.join(LEASE))?;
    let recovered = resolve(&home, Some(&updated), Some(&cfg), SID)?;
    assert_eq!(recovered.pair.unwrap().1.fingerprint(), lease);
    assert!(!home.join(LEASE).exists());
    let mut wrong = updated;
    wrong["fingerprint"] = json!("B".repeat(64));
    assert!(resolve(&home, Some(&wrong), Some(&cfg), SID).is_err());
    Ok(())
}
