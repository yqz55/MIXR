//! Only the listening preference is saved. Host mute and microphone forwarding
//! last at most as long as the selected session.
use super::*;

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum ListenOnly {
    #[default]
    Off,
    Starting,
    On,
    Stopping,
}

#[derive(Default)]
pub(in crate::video) struct Sound {
    volume: Option<u8>,
    before_mute: u8,
    requested: Option<(u8, Instant)>,
    active: bool,
    waiting: Option<bool>,
    listen_only: ListenOnly,
}

impl Sound {
    pub(in crate::video) fn new(preview: bool) -> Self {
        Self {
            volume: preview.then_some(68),
            before_mute: 68,
            ..Self::default()
        }
    }
    pub(in crate::video) fn reset(&mut self) {
        *self = Self::new(false)
    }
    pub(in crate::video) fn report(&mut self, level: u8, muted: bool) {
        let value = if muted { 0 } else { level.min(100) };
        if level > 0 {
            self.before_mute = level.min(100);
        }
        self.volume = Some(value);
        if self.requested.is_some_and(|(n, _)| n == value) {
            self.requested = None;
        }
    }
    fn volume(&self) -> Option<u8> {
        if matches!(self.listen_only, ListenOnly::On | ListenOnly::Stopping) {
            return Some(0);
        }
        self.requested
            .filter(|(_, time)| time.elapsed() < Duration::from_millis(550))
            .map(|(val, _)| val)
            .or(self.volume)
    }
    pub(super) fn speaker(&self) -> &'static str {
        if self.volume() == Some(0) {
            "VolumeX"
        } else {
            "Volume2"
        }
    }
    pub(super) fn summary(&self, t: Theme) -> String {
        match self.volume() {
            Some(0) => t.t("已静音", "Muted").into(),
            Some(v) => format!("{v}%"),
            None => "—".into(),
        }
    }
    pub(in crate::video) fn microphone(&mut self, active: bool) {
        self.active = active;
        self.waiting = None;
    }
    pub(in crate::video) fn sending(&self) -> bool {
        self.active
    }
    pub(in crate::video) fn listen_only(&mut self, on: bool) {
        // A late acknowledgement cannot turn a canceled request back on.
        if !on {
            self.listen_only = ListenOnly::Off;
        } else if self.listen_only == ListenOnly::Starting {
            self.listen_only = ListenOnly::On;
            self.requested = None;
        }
    }
}
impl Tab {
    fn can_audio(&self) -> bool {
        self.selected && self.live && self.rights & rights::AUDIO != 0
    }
    fn toggle_listen_only(&mut self, preview: bool) {
        if !self.can_audio() || !self.device.audio_enabled {
            return;
        }
        let on = match self.sound.listen_only {
            ListenOnly::Off => true,
            ListenOnly::Starting | ListenOnly::On => false,
            ListenOnly::Stopping => return,
        };
        self.sound.listen_only = if on {
            ListenOnly::Starting
        } else {
            ListenOnly::Stopping
        };
        if preview {
            self.sound.listen_only(on);
        } else {
            self.send(Command::ListenOnly(on));
        }
    }
    fn toggle_mic(&mut self, preview: bool) {
        if !self.can_audio() {
            return;
        }
        let on = !self.sound.waiting.unwrap_or(self.sound.active);
        if preview {
            self.sound.microphone(on)
        } else {
            self.sound.waiting = Some(on);
            self.send(Command::Microphone(on));
        }
    }
    pub(super) fn mic_button(&mut self, ui: &mut Ui, t: Theme, at: Pos2, preview: bool) {
        let r = Rect::from_center_size(at, Vec2::splat(32.));
        let active = self.sound.active;
        let hit = hover(ui, t, r, active);
        let hint = if !self.can_audio() {
            t.t("被控端未允许声音", "Audio unavailable")
        } else if self.sound.waiting == Some(true) {
            t.t("正在连接，点击取消", "Connecting. Click to cancel")
        } else if active {
            t.t("停止转发本机麦克风", "Stop forwarding microphone")
        } else {
            t.t("将本机麦克风用作被控端输入", "Use this microphone on host")
        };
        let color = if !self.can_audio() {
            t.hint
        } else if active {
            t.primary
        } else {
            t.text
        };
        t.icon(ui, if active { "Mic" } else { "MicOff" }, at, 19., color);
        if self.sound.waiting.is_some() {
            dot(ui, at + vec2(10., -9.), 2.5, t.primary)
        }
        if hit.on_hover_text(hint).clicked() {
            self.toggle_mic(preview);
        }
    }
    fn set_level(&mut self, level: u8, preview: bool) {
        if !self.can_audio() || self.sound.listen_only != ListenOnly::Off {
            return;
        }
        if preview {
            self.sound.report(level, level == 0);
        } else {
            self.sound.requested = Some((level, Instant::now()));
            self.send(Command::OutputVolume(Some(level)));
        }
    }
    pub(super) fn volume_row(&mut self, ui: &mut Ui, t: Theme, preview: bool) {
        let r = row(ui, 30.);
        label(
            ui,
            r.left_center() + vec2(9., 0.),
            t.t("被控端输出音量", "Host output volume"),
            14.,
            t.ink,
        );
        right(
            ui,
            r.right_center() - vec2(9., 0.),
            self.sound.summary(t),
            13.,
            t.muted,
        );
        if self.sound.listen_only != ListenOnly::Off {
            let r = row(ui, 34.);
            center(
                ui,
                r.center(),
                t.t(
                    "请先关闭「仅在主控端播放」",
                    "Turn off “Play only on this PC” first.",
                ),
                12.,
                t.muted,
            );
            return;
        }
        let Some(level) = self.sound.volume().filter(|_| self.can_audio()) else {
            let space = row(ui, 32.);
            let res = hover(ui, t, space, false);
            let text = if self.can_audio() {
                t.t("读取音量 / 重试", "Read volume / retry")
            } else {
                t.t("当前会话未授权", "Audio unavailable")
            };
            center(ui, res.rect.center(), text, 12., t.muted);
            if res.clicked() && self.can_audio() {
                self.send(Command::OutputVolume(None))
            }
            return;
        };
        let r = row(ui, 34.);
        let mute = Rect::from_center_size(r.left_center() + vec2(18., 0.), Vec2::splat(30.));
        if hover(ui, t, mute, false)
            .on_hover_text(t.t("静音或恢复音量", "Mute or restore volume"))
            .clicked()
        {
            self.set_level(
                if level == 0 {
                    self.sound.before_mute.max(1)
                } else {
                    0
                },
                preview,
            );
        }
        t.icon(ui, self.sound.speaker(), mute.center(), 18., t.text);
        let mut value = level as f32 / 100.;
        inset(
            ui,
            rect(r.left() + 38., r.top() + 4., r.width() - 47., 26.),
            |ui| {
                if dialogs::level_slider(ui, t, &mut value).changed() {
                    self.set_level((value * 100.).round() as u8, preview);
                }
            },
        );
    }
    pub(super) fn sound_options(&mut self, ui: &mut Ui, t: Theme, s: &mut Store) {
        self.volume_row(ui, t, s.preview);
        rule(ui, t);
        let enabled = self.can_audio();
        let listen = self.device.audio_enabled && enabled;
        if switch_row(
            ui,
            t,
            t.t("在本机播放远端声音", "Play host audio here"),
            listen,
            enabled,
        ) {
            self.feature(s, rights::AUDIO, !listen);
        }
        let listen = self.device.audio_enabled && enabled;
        let label = match self.sound.listen_only {
            ListenOnly::Starting => t.t("正在静音，点击取消", "Muting · Cancel"),
            ListenOnly::Stopping => t.t("正在恢复被控端声音", "Restoring host audio"),
            _ => t.t("仅在主控端播放", "Play only on this PC"),
        };
        ui.add_enabled_ui(
            listen && self.sound.listen_only != ListenOnly::Stopping,
            |ui| {
                if switch_row(
                    ui,
                    t,
                    label,
                    self.sound.listen_only == ListenOnly::On,
                    enabled,
                ) {
                    self.toggle_listen_only(s.preview);
                }
            },
        );
        description(
            ui,
            t,
            t.t(
                "临时静音被控端的默认输出，关闭后恢复。",
                "Temporarily mutes the host's default output.",
            ),
        );
        rule(ui, t);
        let mic_label = match self.sound.waiting {
            Some(true) => t.t("正在连接，点击取消", "Connecting · Cancel"),
            Some(false) => t.t("正在停止转发", "Stopping microphone"),
            _ => t.t("转发本机麦克风", "Forward microphone"),
        };
        if switch_row(ui, t, mic_label, self.sound.active, enabled) {
            self.toggle_mic(s.preview);
        }
        description(
            ui,
            t,
            t.t(
                "被控端默认输入会切到 Mixr 虚拟设备，停止转发后恢复。",
                "The host uses Mixr Virtual Device as its default input only while forwarding.",
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn listen_only_needs_an_active_listener_and_a_matching_reply() {
        let store = Store::new(true);
        let mut tab = Tab::new(&store, Device::default());
        tab.toggle_listen_only(false);
        assert!(tab.sound.listen_only == ListenOnly::Off);
        tab.selected = true;
        tab.device.audio_enabled = false;
        tab.toggle_listen_only(false);
        assert!(tab.sound.listen_only == ListenOnly::Off);
        tab.device.audio_enabled = true;
        tab.rights &= !rights::AUDIO;
        tab.toggle_listen_only(false);
        assert!(tab.sound.listen_only == ListenOnly::Off);
        tab.rights |= rights::AUDIO;
        tab.toggle_listen_only(false);
        assert!(tab.sound.listen_only == ListenOnly::Starting);
        tab.set_level(100, true);
        assert_eq!(tab.sound.volume(), Some(68));
        tab.toggle_listen_only(false);
        tab.sound.listen_only(true);
        assert!(tab.sound.listen_only == ListenOnly::Stopping);
        tab.sound.listen_only(false);
        tab.sound.listen_only(true);
        assert!(tab.sound.listen_only == ListenOnly::Off);
    }

    #[test]
    fn stopping_listening_restores_volume_and_keeps_mic_independent() {
        let mut store = Store::new(true);
        preview::setup(&mut store, &mut Workbench::default(), "devices");
        let mut tab = Tab::new(&store, store.snapshot.profile.devices[0].clone());
        tab.selected = true;
        tab.toggle_mic(true);
        tab.toggle_listen_only(true);
        assert!(tab.sound.listen_only == ListenOnly::On);
        tab.set_level(97, true);
        assert_eq!(tab.sound.volume(), Some(0));
        tab.feature(&mut store, rights::AUDIO, false);
        assert_eq!(tab.sound.volume(), Some(68));
        assert!(tab.sound.sending());
        tab.feature(&mut store, rights::AUDIO, true);
        assert!(tab.sound.listen_only == ListenOnly::Off);
        tab.toggle_listen_only(true);
        tab.release();
        assert!(tab.sound.listen_only == ListenOnly::Off);
        assert!(!tab.sound.sending());
    }

    #[test]
    fn forwarding_requires_a_local_action_even_with_audio_permission() {
        let store = Store::new(true);
        let mut tab = Tab::new(&store, Device::default());
        tab.selected = true;
        assert!(tab.can_audio());
        assert!(!tab.sound.sending() && tab.sound.waiting.is_none());
        tab.toggle_mic(store.preview);
        assert!(tab.sound.sending());
        tab.toggle_mic(store.preview);
        assert!(!tab.sound.sending());
        tab.rights &= !rights::AUDIO;
        tab.toggle_mic(store.preview);
        assert!(!tab.sound.sending());
    }

    #[test]
    fn mute_keeps_endpoint_value_and_new_tabs_are_silent() {
        let mut audio = Sound::new(false);
        assert_eq!(audio.volume(), None);
        audio.report(72, true);
        assert_eq!(audio.before_mute, 72);
        assert_eq!(audio.volume(), Some(0));
        audio.requested = Some((41, Instant::now()));
        audio.report(35, false);
        assert_eq!(audio.volume(), Some(41));
        audio.report(41, false);
        assert!(audio.requested.is_none());
        audio.microphone(true);
        audio.reset();
        assert!(!audio.sending() && audio.volume().is_none());
    }
}
