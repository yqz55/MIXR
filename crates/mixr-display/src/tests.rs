use super::*;
use std::sync::{Arc, Mutex};
#[derive(Default)]
struct Fake {
    changes: Vec<String>,
    fail: bool,
    pinned: bool,
    multiple: bool,
}
type State = Arc<Mutex<Fake>>;
impl Backend for State {
    fn extend(&self, _: &str, _: &str, req: &ExtendRequest) -> Result<Box<dyn AdditionalOutput>> {
        let mut f = self.lock().unwrap();
        ensure!(!f.pinned, "pinned");
        let index = (1..4)
            .find(|i| !req.occupied.contains(&format!("display-{i}")))
            .unwrap();
        let original = ScreenPlan::parse(&format!("{index:064x}"), "1920x1080@60")?;
        let plan = ScreenPlan::parse(&original.id, &format!("{}@60", req.resolution))?;
        f.changes.push(format!("open-{index}"));
        Ok(Box::new(FakeExtension {
            state: self.clone(),
            index,
            name: format!("display-{index}"),
            original,
            plan,
        }))
    }
    fn capture_output(&self, index: usize) -> Result<String> {
        ensure!(index < 2, "invalid index");
        Ok(if index == 0 { "F" } else { "B" }.repeat(64))
    }
    fn read_scale(&self, _: &ScreenPlan) -> Result<ScreenScale> {
        ScreenScale::decode(-1, -1, 2)
    }
    fn inspect(&self) -> Result<Inventory> {
        let f = self.lock().unwrap();
        let id = "F".repeat(64);
        let mut inventory = Inventory {
            preferred: id.clone(),
            count: if f.multiple { 2 } else { 1 },
            capture_pinned: f.pinned,
            can_create: !f.pinned,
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
        };
        if f.multiple && !f.pinned {
            let mut second = inventory.outputs[0].clone();
            second.output.id = "B".repeat(64);
            second.output.approved = false;
            second.modes = vec!["1280x800@60".into()];
            inventory.outputs.push(second);
        }
        Ok(inventory)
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
fn choices_use_host_pin_and_lease_token() -> Result<()> {
    let (mut s, state) = setup();
    let options = |s: &mut Server, token: &str| -> Result<QuickOffer> {
        let reply = s.handle("a", "f", "super-choices", token, true)?;
        Ok(serde_json::from_str(&reply)?)
    };
    let free = options(&mut s, "")?;
    assert_eq!(free.display_count, 1);
    assert!(free.resolutions()?.iter().any(|p| p.id == demand_key()));
    assert!(options(&mut s, "s").is_err());
    assert!(options(&mut s, "d").is_err());
    state.lock().unwrap().pinned = true;
    let pinned = options(&mut s, "")?;
    assert_eq!(pinned.display_count, 0);
    assert_eq!(pinned.resolutions()?.len(), 2);
    assert!(reserve(&mut s, &demand_key(), "1920x1080@0", None).is_err());
    let grant = reserve(&mut s, &pinned.output.id, "1280x720@60", None)?;
    assert!(grant.in_place);
    s.handle("a", "f", "super-live", &grant.token, true)?;
    assert!(options(&mut s, "").is_err());
    assert!(options(&mut s, &format!("s{}", grant.token)).is_err());
    assert!(options(&mut s, &grant.token)?.windows_scale.is_some());
    let scale = serde_json::json!({
        "Token": grant.token,
        "Output": pinned.output.id,
        "Mode": "1280x720@60",
        "Expected": 150,
        "Percent": 175,
    });
    s.handle("a", "f", "super-dpi", &scale.to_string(), true)?;
    s.handle("a", "f", "super-end", &grant.token, false)?;
    assert!(options(&mut s, &grant.token).is_err());
    state.lock().unwrap().multiple = true;
    let grant = reserve(&mut s, &pinned.output.id, "1280x720@60", None)?;
    assert!(grant.in_place);
    Ok(())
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
    let opts: QuickOffer =
        serde_json::from_str(&s.handle("a", "f", "super-choices", &next.token, true)?)?;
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

#[test]
fn physical_modes_win_and_missing_resolutions_use_the_verified_fallback() -> Result<()> {
    let (mut host, state) = setup();
    let mut offer: QuickOffer =
        serde_json::from_str(&host.handle("a", "f", "super-choices", "", true)?)?;
    let plans = offer.resolutions()?;
    let hd = plans.iter().find(|p| p.resolution == "1920x1080").unwrap();
    assert_eq!(hd.id, offer.output.id);
    assert_eq!(hd.rate, 60);
    assert!(!offer.output_for(hd).unwrap().virtual_output);
    let uhd = plans.iter().find(|p| p.resolution == "3840x2160").unwrap();
    assert_eq!(uhd.id, demand_key());
    assert!(offer.output_for(uhd).unwrap().virtual_output);
    assert_eq!(uhd.rate, 0);
    offer.alternatives = None;
    assert!(
        !offer
            .resolutions()?
            .iter()
            .any(|p| p.resolution == "3840x2160")
    );
    assert!(state.lock().unwrap().changes.is_empty());
    Ok(())
}

#[test]
fn reading_scale_never_changes_the_host_or_permits_unleased_writes() -> Result<()> {
    let (mut host, state) = setup();
    let choices = |host: &mut Server, query: &str| -> Result<QuickOffer> {
        Ok(serde_json::from_str(&host.handle(
            "a",
            "f",
            "super-choices",
            query,
            true,
        )?)?)
    };
    let offer = choices(&mut host, "")?;
    assert_eq!(
        offer.windows_scale.unwrap(),
        ScreenScale::decode(-1, -1, 2)?
    );
    let scale = ScaleRequest {
        token: String::new(),
        output: offer.output.id,
        mode: offer.before,
        expected: 100,
        percent: 125,
    };
    assert!(
        host.handle("a", "f", "super-dpi", &serde_json::to_string(&scale)?, true)
            .is_err()
    );
    assert!(!host.busy());
    state.lock().unwrap().multiple = true;
    let multi = choices(&mut host, "display:0")?;
    assert_eq!(multi.windows_scale, Some(ScreenScale::decode(-1, -1, 2)?));
    assert_eq!(multi.scale_issue, None);
    let other = choices(&mut host, "display:1")?;
    assert_eq!(other.output.id, "B".repeat(64));
    assert_eq!(other.before, "1280x800@60");
    assert_eq!(other.scale_issue.as_deref(), Some("denied"));
    assert!(reserve(&mut host, &other.output.id, &other.before, None).is_err());
    assert!(choices(&mut host, "display:2").is_err());
    assert!(choices(&mut host, "display:128").is_err());
    assert!(state.lock().unwrap().changes.is_empty());
    Ok(())
}

#[test]
fn lost_media_releases_the_initial_layout_after_a_confirmed_grant() -> Result<()> {
    let (mut host, state) = setup();
    let first = reserve(&mut host, &"F".repeat(64), "1280x720@60", None)?;
    host.handle("a", "f", "super-live", &first.token, true)?;
    host.observe_media(false);
    let lost = host.active.as_mut().unwrap().lost.as_mut().unwrap();
    *lost -= Duration::from_secs(4);
    host.tick();
    assert!(!host.busy());
    assert_eq!(state.lock().unwrap().changes, ["1280x720@60", "restore"]);
    Ok(())
}

#[test]
fn dpi_reservation_refuses_a_different_mode_or_output() -> Result<()> {
    let (mut host, state) = setup();
    let request = |host: &mut Server, id: &str, mode: &str| -> Result<QuickGrant> {
        let data = serde_json::to_string(&QuickChange {
            plan: ScreenPlan::parse(id, mode)?,
            previous: None,
        })?;
        Ok(serde_json::from_str(&host.handle(
            "a",
            "f",
            "super-scale",
            &data,
            true,
        )?)?)
    };
    let id = "F".repeat(64);
    assert!(request(&mut host, &id, "1280x720@60").is_err());
    assert!(request(&mut host, &id, "1920x1080@120").is_err());
    assert!(request(&mut host, &demand_key(), "1920x1080@0").is_err());
    state.lock().unwrap().multiple = true;
    let grant = request(&mut host, &id, "1920x1080@60")?;
    assert!(grant.in_place);
    assert!(
        host.handle("a", "f", "super-commit", &grant.token, true)
            .is_err()
    );
    assert!(state.lock().unwrap().changes.is_empty());
    host.handle("a", "f", "super-live", &grant.token, true)?;
    host.handle("a", "f", "super-end", &grant.token, true)?;
    assert_eq!(state.lock().unwrap().changes, ["1920x1080@60", "restore"]);
    Ok(())
}

struct FakeExtension {
    state: State,
    index: usize,
    name: String,
    original: ScreenPlan,
    plan: ScreenPlan,
}
impl Drop for FakeExtension {
    fn drop(&mut self) {
        self.state
            .lock()
            .unwrap()
            .changes
            .push(format!("close-{}", self.index));
    }
}
impl AdditionalOutput for FakeExtension {
    fn original(&self) -> &ScreenPlan {
        &self.original
    }
    fn gdi(&self) -> &str {
        &self.name
    }
    fn index(&self) -> Result<usize> {
        Ok(self.index)
    }
    fn choice(&self) -> Result<VirtualChoice> {
        Ok(VirtualChoice {
            output: ScreenOffer {
                id: self.original.id.clone(),
                label: self.name.clone(),
                approved: true,
                temporary: false,
                virtual_output: self.index > 1,
            },
            modes: vec![self.plan.mode(), self.original.mode(), "1280x720@60".into()],
        })
    }
    fn resize(&mut self, plan: &ScreenPlan) -> Result<()> {
        self.plan = plan.clone();
        self.state
            .lock()
            .unwrap()
            .changes
            .push(format!("resize-{}-{}", self.index, plan.mode()));
        Ok(())
    }
    fn scale(&mut self, change: Option<&ScaleRequest>) -> Result<ScreenScale> {
        if let Some(change) = change {
            self.state
                .lock()
                .unwrap()
                .changes
                .push(format!("dpi-{}-{}", self.index, change.percent));
        }
        ScreenScale::decode(-2, 0, 2)
    }
    fn pulse(&mut self) -> bool {
        true
    }
}
fn additional(s: &mut Server) -> Result<ExtensionGrant> {
    let request = ExtendRequest {
        occupied: vec!["display-0".into()],
        resolution: "2560x1440".into(),
        scale: Some(125),
    };
    Ok(serde_json::from_str(&s.handle(
        "a",
        "f",
        "super-extend",
        &serde_json::to_string(&request)?,
        true,
    )?)?)
}
#[test]
fn reservations_and_independent_changes_survive_primary_close() -> Result<()> {
    let (mut s, state) = setup();
    let first = reserve(&mut s, &"F".repeat(64), "1280x720@60", None)?;
    s.handle("a", "f", "super-live", &first.token, true)?;
    let second = additional(&mut s)?;
    let third = additional(&mut s)?;
    assert_eq!((second.index, third.index), (1, 2));
    assert_ne!(second.token, third.token);
    assert!(s.has_extensions());
    assert_eq!(s.extension_gdi("a", "f", &third.token)?, "display-2");
    assert!(s.extension_alive("a", "f", &third.token));
    assert!(!s.extension_alive("a", "g", &third.token));
    assert!(s.extension_gdi("b", "f", &third.token).is_err());
    assert!(s.extension_gdi("a", "g", &third.token).is_err());
    assert!(
        s.handle("a", "f", "super-choices", &third.token, false)
            .is_err()
    );
    assert!(
        s.handle("a", "g", "super-pulse", &third.token, true)
            .is_err()
    );
    assert!(
        reserve(
            &mut s,
            &second.plan.id,
            "1280x720@60",
            Some(third.token.clone())
        )
        .is_err()
    );
    let change = reserve(
        &mut s,
        &third.plan.id,
        "1280x720@60",
        Some(third.token.clone()),
    )?;
    assert!(change.in_place);
    assert_eq!(change.token, third.token);
    assert!(
        s.handle("a", "f", "super-live", &second.token, true)
            .is_err()
    );
    s.handle("a", "f", "super-live", &third.token, true)?;
    s.release_primary()?;
    assert!(s.busy());
    assert_eq!(s.owner(), Some(("a", "f")));
    assert!(reserve(&mut s, &demand_key(), "1920x1080@0", None).is_err());
    let choices = |s: &mut Server, t: &str| -> Result<QuickOffer> {
        Ok(serde_json::from_str(&s.handle(
            "a",
            "f",
            "super-choices",
            t,
            true,
        )?)?)
    };
    let primary = choices(&mut s, "")?;
    assert!(primary.alternatives.is_none());
    let offer = choices(&mut s, &third.token)?;
    assert_eq!(offer.before, "1920x1080@60");
    assert_eq!(offer.modes[0], "1280x720@60");
    assert_eq!(choices(&mut s, &second.token)?.modes[0], "2560x1440@60");
    let scale = ScaleRequest {
        token: third.token.clone(),
        output: third.plan.id,
        mode: offer.modes[0].clone(),
        expected: 150,
        percent: 175,
    };
    s.handle("a", "f", "super-dpi", &serde_json::to_string(&scale)?, true)?;
    s.handle("a", "g", "super-end", &second.token, false)?;
    assert!(s.extension_gdi("a", "f", &second.token).is_ok());
    s.handle("a", "f", "super-end", &second.token, false)?;
    assert!(s.extension_gdi("a", "f", &second.token).is_err());
    assert!(!s.extension_alive("a", "f", &second.token));
    s.handle("a", "f", "super-pulse", &third.token, true)?;
    s.release()?;
    assert!(!s.busy());
    assert_eq!(
        state.lock().unwrap().changes,
        [
            "1280x720@60",
            "open-1",
            "open-2",
            "resize-2-1280x720@60",
            "restore",
            "dpi-2-175",
            "close-1",
            "close-2",
        ]
    );
    Ok(())
}

#[test]
fn extensions_honor_pins_exclusive_projection_and_media_loss() -> Result<()> {
    let (mut s, state) = setup();
    state.lock().unwrap().pinned = true;
    assert!(additional(&mut s).is_err());
    state.lock().unwrap().pinned = false;
    let super_screen = reserve(&mut s, &demand_key(), "1920x1080@0", None)?;
    assert!(additional(&mut s).is_err());
    s.handle("a", "f", "super-commit", &super_screen.token, true)?;
    assert!(additional(&mut s).is_err());
    s.release_primary()?;
    let extra = additional(&mut s)?;
    s.observe_media(false);
    s.observe_media(true);
    s.tick();
    assert!(s.busy());
    s.observe_media(false);
    *s.extensions[0].lost.as_mut().unwrap() -= Duration::from_secs(4);
    s.tick();
    assert!(s.extension_gdi("a", "f", &extra.token).is_err());
    assert!(!s.busy());
    Ok(())
}
