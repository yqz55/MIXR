use super::*;
use std::cell::{Cell, RefCell};

const MIC: &str = "in-cable";
const SPEAKER: &str = "out-speaker";

fn ids(names: [&str; 3]) -> Defaults {
    names.map(|id| Some(id.to_owned()))
}

struct Mock {
    input: RefCell<Defaults>,
    output: RefCell<Defaults>,
    muted: Cell<bool>,
    writes: Cell<usize>,
    fail: Cell<Option<ERole>>,
}

impl Mock {
    fn new() -> Self {
        Self {
            input: RefCell::new(ids(["in-麦克风", "in-usb", "in-headset"])),
            output: RefCell::new(ids([SPEAKER, "out-hdmi", "out-headset"])),
            muted: Cell::new(false),
            writes: Cell::new(0),
            fail: Cell::new(None),
        }
    }
}

impl AudioPolicy for Mock {
    fn current(&self, flow: EDataFlow, role: ERole) -> io::Result<Option<String>> {
        let devices = if flow == eCapture {
            &self.input
        } else {
            &self.output
        };
        Ok(devices.borrow()[role.0 as usize].clone())
    }

    fn select(&self, flow: EDataFlow, id: &str, role: ERole) -> io::Result<()> {
        assert_eq!(flow == eCapture, id.starts_with("in-"));
        if self.fail.get() == Some(role) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let devices = if id.starts_with("in-") {
            &self.input
        } else {
            &self.output
        };
        devices.borrow_mut()[role.0 as usize] = Some(id.into());
        self.writes.set(self.writes.get() + 1);
        Ok(())
    }

    fn virtual_device(&self, id: &str) -> io::Result<bool> {
        Ok(matches!(id, MIC | "in-other-cable" | "out-cable"))
    }

    fn muted(&self, id: &str) -> io::Result<bool> {
        assert_eq!(id, SPEAKER, "must address the original output by ID");
        Ok(self.muted.get())
    }

    fn mute(&self, id: &str, on: bool) -> io::Result<()> {
        assert_eq!(id, SPEAKER);
        self.muted.set(on);
        self.writes.set(self.writes.get() + 1);
        Ok(())
    }
}

fn recovered(change: &Change) -> Change {
    serde_json::from_slice(&serde_json::to_vec(change).unwrap()).unwrap()
}

#[test]
fn independent_routes_recover_all_roles_and_mute_after_restart() -> io::Result<()> {
    let audio = Mock::new();
    let original = audio.snapshot(eCapture)?;
    let input = Change::prepare(&audio, Direction::Input, MIC)?;
    let output = Change::prepare(&audio, Direction::Output, SPEAKER)?;
    input.apply(&audio, &|| true)?;
    output.apply(&audio, &|| true)?;
    assert_eq!(audio.snapshot(eCapture)?, ids([MIC; 3]));
    assert!(audio.muted.get());
    recovered(&input).restore(&audio)?;
    assert_eq!(audio.snapshot(eCapture)?, original);
    output.check(&audio)?;
    recovered(&output).restore(&audio)?;
    assert!(!audio.muted.get());
    input.restore(&audio)?;
    output.restore(&audio)?;
    assert_eq!(audio.writes.get(), 8);
    Ok(())
}

#[test]
fn no_takeover_of_a_manual_selection_even_another_virtual_endpoint() -> io::Result<()> {
    let audio = Mock::new();
    let change = Change::prepare(&audio, Direction::Input, MIC)?;
    change.apply(&audio, &|| true)?;
    audio.input.replace(ids(["in-new", "in-other-cable", MIC]));
    assert!(change.check(&audio).is_err());
    change.restore(&audio)?;
    assert_eq!(
        audio.snapshot(eCapture)?,
        ids(["in-new", "in-other-cable", "in-headset"])
    );
    Ok(())
}

#[test]
fn permission_revoked_mid_switch_can_undo_partial_writes() -> io::Result<()> {
    for stop_after in 0..=3 {
        let audio = Mock::new();
        let original = audio.snapshot(eCapture)?;
        let change = Change::prepare(&audio, Direction::Input, MIC)?;
        let err = change
            .apply(&audio, &|| audio.writes.get() < stop_after)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(audio.writes.get(), stop_after);
        change.restore(&audio)?;
        assert_eq!(audio.snapshot(eCapture)?, original);
    }
    Ok(())
}

#[test]
fn missing_or_failed_role_does_not_prevent_other_roles_recovering() -> io::Result<()> {
    let audio = Mock::new();
    let original = audio.snapshot(eCapture)?;
    let change = Change::prepare(&audio, Direction::Input, MIC)?;
    audio.fail.set(Some(eMultimedia));
    assert!(change.apply(&audio, &|| true).is_err());
    change.restore(&audio)?;
    assert_eq!(audio.snapshot(eCapture)?, original);
    audio.fail.set(None);
    change.apply(&audio, &|| true)?;
    audio.fail.set(Some(eMultimedia));
    assert!(change.restore(&audio).is_err());
    assert_eq!(
        audio.snapshot(eCapture)?,
        ids(["in-麦克风", MIC, "in-headset"])
    );
    audio.fail.set(None);
    change.restore(&audio)?;
    assert_eq!(audio.snapshot(eCapture)?, original);

    audio.input.borrow_mut()[1] = None;
    let missing = audio.snapshot(eCapture)?;
    let change = Change::prepare(&audio, Direction::Input, MIC)?;
    assert!(change.apply(&audio, &|| true).is_err());
    change.restore(&audio)?;
    assert_eq!(audio.snapshot(eCapture)?, missing);
    Ok(())
}

#[test]
fn existing_mute_and_manual_unmute_are_never_undone() -> io::Result<()> {
    let audio = Mock::new();
    let pending = Change::prepare(&audio, Direction::Output, SPEAKER)?;
    assert_eq!(
        pending.apply(&audio, &|| false).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    audio.muted.set(true);
    assert!(pending.apply(&audio, &|| true).is_err());
    let change = Change::prepare(&audio, Direction::Output, SPEAKER)?;
    change.apply(&audio, &|| true)?;
    recovered(&change).restore(&audio)?;
    assert!(audio.muted.get());
    assert_eq!(audio.writes.get(), 0);

    audio.muted.set(false);
    let change = Change::prepare(&audio, Direction::Output, SPEAKER)?;
    change.apply(&audio, &|| true)?;
    audio.muted.set(false);
    assert!(change.check(&audio).is_err());
    change.restore(&audio)?;
    assert_eq!(audio.writes.get(), 1);
    Ok(())
}

#[test]
fn playback_switch_restores_only_the_original_speaker() -> io::Result<()> {
    let audio = Mock::new();
    assert!(Change::prepare(&audio, Direction::Input, "in-usb").is_err());
    let change = Change::prepare(&audio, Direction::Output, SPEAKER)?;
    change.apply(&audio, &|| true)?;
    audio.output.replace(ids(["out-headset"; 3]));
    assert!(change.check(&audio).is_err());
    change.restore(&audio)?;
    assert!(!audio.muted.get());
    assert_eq!(audio.snapshot(eRender)?, ids(["out-headset"; 3]));
    assert!(Change::prepare(&audio, Direction::Output, SPEAKER).is_err());
    audio.output.replace(ids(["out-cable"; 3]));
    assert!(Change::prepare(&audio, Direction::Output, "out-cable").is_err());
    Ok(())
}

#[test]
fn install_restores_only_defaults_taken_over_by_the_cable() -> io::Result<()> {
    let audio = Mock::new();
    let mut output = audio.snapshot(eRender)?;
    let input = audio.snapshot(eCapture)?;
    output[1] = None;
    audio
        .output
        .replace(ids(["out-cable", "out-cable", "out-tv"]));
    audio.input.replace(ids(["in-new", MIC, "in-headset"]));
    restore_defaults(&audio, eRender, &output, None)?;
    restore_defaults(&audio, eCapture, &input, None)?;
    assert_eq!(
        audio.snapshot(eRender)?,
        ids([SPEAKER, "out-cable", "out-tv"])
    );
    assert_eq!(
        audio.snapshot(eCapture)?,
        ids(["in-new", "in-usb", "in-headset"])
    );
    assert_eq!(audio.writes.get(), 2);
    Ok(())
}

#[test]
fn delayed_enumeration_does_not_discard_the_original_input() -> io::Result<()> {
    let audio = Mock::new();
    let before = audio.snapshot(eCapture)?;
    let input = Change::prepare(&audio, Direction::Input, MIC)?;
    input.apply(&audio, &|| true)?;
    audio.input.borrow_mut()[0] = None;
    assert!(input.restore(&audio).is_err());
    audio.input.borrow_mut()[0] = Some(MIC.into());
    recovered(&input).restore(&audio)?;
    assert_eq!(audio.snapshot(eCapture)?, before);
    Ok(())
}
