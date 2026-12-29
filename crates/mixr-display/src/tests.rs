use super::*;
use std::sync::{Arc, Mutex};
#[derive(Default)]
struct Fake {
    changes: Vec<String>,
    fail: bool,
}
type State = Arc<Mutex<Fake>>;
impl Backend for State {
    fn inspect(&self, _: bool) -> Result<Inventory> {
        let id = "F".repeat(64);
        Ok(Inventory {
            preferred: id.clone(),
            count: 1,
            can_create: true,
            outputs: vec![VirtualChoice {
                output: ScreenOffer {
                    id,
                    label: "Test".into(),
                    approved: true,
                    virtual_output: false,
                    temporary: false,
                },
                modes: vec![
                    "1920x1080@60".into(),
                    "1920x1080@120".into(),
                    "1280x720@60".into(),
                ],
            }],
        })
    }
    fn apply(&mut self, l: &Lease, _: bool) -> Result<String> {
        let mut f = self.lock().unwrap();
        f.changes.push(l.plan.mode());
        ensure!(!f.fail, "failure");
        Ok("OK".into())
    }
    fn scale(&mut self, _: &Lease, _: Option<&ScaleRequest>) -> Result<ScreenScale> {
        ScreenScale::decode(-2, 0, 5)
    }
    fn permitted(&self, _: &Lease) -> bool {
        true
    }
    fn pulse(&mut self) -> bool {
        true
    }
    fn restore(&mut self) -> Result<bool> {
        self.lock().unwrap().changes.push("restore".into());
        Ok(true)
    }
}
fn setup() -> (Server, State) {
    let state = State::default();
    (Server::with(Box::new(state.clone())), state)
}
fn reserve(s: &mut Server, id: &str, mode: &str, previous: Option<String>) -> Result<QuickGrant> {
    let change = QuickChange {
        plan: ScreenPlan::parse(id, mode)?,
        previous,
        stream: false,
    };
    Ok(serde_json::from_str(&s.handle(
        "a",
        "f",
        "super-direct",
        &serde_json::to_string(&change)?,
        true,
    )?)?)
}
#[test]
fn expiry_and_identity() -> Result<()> {
    let (mut s, state) = setup();
    let grant = reserve(&mut s, &"F".repeat(64), "1280x720@60", None)?;
    assert!(state.lock().unwrap().changes.is_empty());
    assert!(grant.in_place);
    assert_eq!(grant.token.len(), 44);
    assert!(
        s.handle("a", "g", "super-live", &grant.token, true)
            .is_err()
    );
    assert!(
        s.handle("a", "f", "super-live", &grant.token, false)
            .is_err()
    );
    s.handle("a", "f", "super-live", &grant.token, true)?;
    assert!(
        s.handle("a", "f", "super-live", &grant.token, true)
            .is_err()
    );
    s.handle("b", "f", "super-end", &grant.token, false)?;
    assert!(s.busy());
    s.handle("a", "f", "super-pulse", &grant.token, true)?;
    s.active.as_mut().unwrap().deadline = Instant::now();
    s.tick();
    assert!(!s.busy());
    assert_eq!(state.lock().unwrap().changes, ["1280x720@60", "restore"]);
    Ok(())
}
#[test]
fn adjustment_keeps_baseline() -> Result<()> {
    let (mut s, state) = setup();
    let key = "F".repeat(64);
    let first = reserve(&mut s, &key, "1280x720@60", None)?;
    s.handle("a", "f", "super-live", &first.token, true)?;
    assert!(
        reserve(
            &mut s,
            &demand_key(),
            "1920x1080@0",
            Some(first.token.clone())
        )
        .is_err()
    );
    let next = reserve(&mut s, &key, "1920x1080@120", Some(first.token.clone()))?;
    s.handle("a", "f", "super-live", &next.token, true)?;
    assert!(
        s.handle("a", "f", "super-pulse", &first.token, true)
            .is_err()
    );
    let opts: QuickOffer = serde_json::from_str(&s.handle(
        "a",
        "f",
        "super-choices",
        &format!("d{}", next.token),
        true,
    )?)?;
    assert_eq!(opts.before, "1920x1080@60");
    assert_eq!(opts.resolutions()?.len(), 2);
    s.handle("a", "f", "super-end", &next.token, false)?;
    assert_eq!(
        state.lock().unwrap().changes,
        ["1280x720@60", "1920x1080@120", "restore"]
    );
    Ok(())
}
#[test]
fn reject_bad_data_and_rollback() -> Result<()> {
    let (mut s, state) = setup();
    for mode in [
        "1920x1080@1",
        "0320x200@60",
        "300x200@60",
        "1920x1080@+10",
        "1920x1080@1@3",
        "640x480@60",
    ] {
        assert!(reserve(&mut s, &"F".repeat(64), mode, None).is_err());
    }
    let request = reserve(&mut s, &demand_key(), "1920x1080@0", None)?;
    assert!(!request.in_place);
    assert!(
        s.handle("a", "f", "super-live", &request.token, true)
            .is_err()
    );
    state.lock().unwrap().fail = true;
    assert!(
        s.handle("a", "f", "super-commit", &request.token, true)
            .is_err()
    );
    assert_eq!(state.lock().unwrap().changes, ["1920x1080@0", "restore"]);
    Ok(())
}
#[test]
fn relative_dpi_range() -> Result<()> {
    let s = ScreenScale::decode(-2, -1, 5)?;
    assert_eq!(s.current, 125);
    assert_eq!(s.recommended, 150);
    assert_eq!(s.offset(300)?, 5);
    assert!(s.offset(400).is_err());
    for (min, cur, max) in [(i32::MIN, 0, i32::MAX), (-2, 6, 5), (-5, 0, 8), (1, 2, 3)] {
        assert!(ScreenScale::decode(min, cur, max).is_err());
    }
    Ok(())
}
