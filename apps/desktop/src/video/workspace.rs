//! A tab owns its session, a window owns the local presentation state. Moving
//! a tab never drops the connection or hands a lease to a different display.
use super::*;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub struct Workspace {
    pub(super) windows: Vec<Window>,
    current: u64,
    next: u64,
    pub focus: bool,
    drag: Option<strip::Drag>,
}

impl Window {
    fn activate(&mut self, index: usize) {
        if self.active != index {
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.select(false);
                tab.surface.hide();
                tab.menu = None;
            }
            self.active = index;
        }
    }

    fn take(&mut self, index: usize) -> Tab {
        let mut tab = self.tabs.remove(index);
        if index < self.active || self.active == self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        tab.foreground(false);
        tab.surface.hide();
        tab.menu = None;
        tab.hover = None;
        tab
    }

    fn insert(&mut self, mut tab: Tab, index: usize) {
        if let Some(old) = self.tabs.get_mut(self.active) {
            old.select(false);
            old.surface.hide();
            old.menu = None;
        }
        tab.menu = None;
        self.active = index.min(self.tabs.len());
        self.tabs.insert(self.active, tab);
    }
}

impl Workspace {
    fn tabs(&self) -> impl Iterator<Item = &Tab> {
        self.windows.iter().flat_map(|w| &w.tabs)
    }
    fn current_index(&self) -> Option<usize> {
        self.windows.iter().position(|w| w.id == self.current)
    }
    pub fn has(&self, d: Option<&Device>) -> bool {
        self.tabs()
            .any(|tab| d.is_none_or(|v| same(&tab.device, v)))
    }
    pub fn active_name(&self) -> Option<String> {
        let window = &self.windows[self.current_index()?];
        let tab = window.tabs.get(window.active)?;
        Some(format!("{}   ·   {}", tab.device.name, tab.device.address))
    }
    pub fn is_open(&self) -> bool {
        !self.windows.is_empty()
    }
    pub fn close_active(&mut self) {
        if let Some(i) = self.current_index() {
            let active = self.windows[i].active;
            self.windows[i].take(active);
            self.cleanup();
        }
    }
    fn cleanup(&mut self) {
        self.windows.retain(|w| !w.tabs.is_empty());
        if self.current_index().is_none() {
            self.current = self.windows.last().map_or(0, |w| w.id);
            self.focus = self.is_open();
        }
        if self
            .drag
            .as_ref()
            .is_some_and(|d| !self.tabs().any(|t| t.id == d.tab))
        {
            self.drag = None;
        }
    }
    pub fn apply_quality(&mut self, device: &Device) -> bool {
        if let Some(tab) = self
            .windows
            .iter_mut()
            .flat_map(|w| &mut w.tabs)
            .find(|v| v.number == 1 && same(&v.device, device))
        {
            if tab.session.is_some() {
                tab.apply_quality(device);
                return true;
            }
            dialogs::copy_quality(&mut tab.device, device);
        }
        false
    }
    fn push_window(&mut self, tab: Tab, position: Option<Pos2>, initial_size: Option<Vec2>) {
        self.current = self.next;
        self.next += 1;
        self.windows.push(Window {
            id: self.current,
            position,
            initial_size,
            tabs: vec![tab],
            ..Default::default()
        });
        self.focus = true;
    }
    pub fn open(&mut self, s: &Store, d: Device) {
        self.focus = true;
        let existing = self
            .windows
            .iter()
            .enumerate()
            .flat_map(|(w, win)| win.tabs.iter().enumerate().map(move |(i, t)| (w, i, t)))
            .filter(|(_, _, t)| same(&t.device, &d))
            .min_by_key(|(_, _, t)| (!t.live, !t.connecting(), t.number))
            .map(|(w, i, _)| (w, i));
        if let Some((w, i)) = existing {
            self.current = self.windows[w].id;
            self.windows[w].activate(i);
            if !self.windows[w].tabs[i].live && !self.windows[w].tabs[i].connecting() {
                self.reconnect(s, w);
            }
        } else if let Some(w) = self.current_index() {
            let window = &mut self.windows[w];
            window.insert(Tab::new(s, d), window.tabs.len());
        } else {
            self.push_window(Tab::new(s, d), None, None);
        }
    }

    fn add(&mut self, s: &Store, w: usize) {
        let window = &self.windows[w];
        let source = &window.tabs[window.active];
        if !source.live
            || source.rights & rights::DISPLAY == 0
            || source.screen_busy()
            || source.size.min_elem() < 1.
        {
            return;
        }
        let number = (1..)
            .find(|&n| {
                !self
                    .tabs()
                    .any(|tab| same(&source.device, &tab.device) && tab.number == n)
            })
            .unwrap();
        let tab = Tab::extra(s, source, number, source.device.clone(), source.size);
        let index = window.tabs.len();
        self.windows[w].insert(tab, index);
    }

    fn reconnect(&mut self, s: &Store, w: usize) {
        let i = self.windows[w].active;
        let old = &self.windows[w].tabs[i];
        let mut replacement = if let Some(source) = self
            .tabs()
            .find(|tab| tab.live && same(&old.device, &tab.device))
        {
            let size = if old.size.min_elem() > 0. {
                old.size
            } else {
                source.size
            };
            Tab::extra(s, source, old.number, old.device.clone(), size)
        } else {
            Tab::new(s, old.device.clone())
        };
        replacement.number = old.number;
        self.windows[w].tabs[i] = replacement;
    }

    pub fn preview(&mut self, s: &Store, page: &str) {
        *self = Self::default();
        let fullscreen = page.starts_with("fullscreen");
        let mut tab = Tab::new(s, s.snapshot.profile.devices[1].clone());
        tab.size = vec2(2560., 1440.);
        tab.display = Some(0);
        tab.menu = match page {
            "sound" => Some(Menu::Sound),
            "screen" => Some(Menu::Sizes),
            "session" | "fullscreen-controls" => Some(Menu::Control),
            "fullscreen-pointer" => Some(Menu::Pointer),
            "fullscreen-quality" => Some(Menu::Quality),
            _ => None,
        };
        tab.live = page != "offline";
        if page == "screen" {
            tab.preview_screens(true);
        }
        self.push_window(tab, None, None);
        self.focus = false;
        self.windows[0].preview_fullscreen = fullscreen;
        if page == "session" {
            // Keep the multi-host fixture for session lifecycle tests.
            let mut other = Tab::new(s, s.snapshot.profile.devices[0].clone());
            other.size = vec2(1920., 1080.);
            self.windows[0].tabs.push(other);
        } else if page.starts_with("displays") || (fullscreen && page != "fullscreen-single") {
            let window = &mut self.windows[0];
            let count = if page.contains("displays") { 3 } else { 2 };
            for n in 2..=count {
                let first = &window.tabs[0];
                let other = Tab::extra(s, first, n, first.device.clone(), first.size);
                window.tabs.push(other);
            }
            if count == 3 {
                window.active = 1;
            }
            if page == "displays-detached" {
                let tab = window.take(2);
                self.push_window(
                    tab,
                    Some(pos2(240., 180.)),
                    Some(vec2(640., 360. + TITLE_HEIGHT)),
                );
            }
        }
    }

    fn poll(&mut self, s: &mut Store) {
        let mut counts = std::collections::HashMap::new();
        for window in &mut self.windows {
            for tab in &mut window.tabs {
                tab.poll(s);
                if tab.live || tab.connecting() {
                    *counts.entry(tab.device.address.clone()).or_insert(0usize) += 1;
                }
                if let Some(current) = s
                    .snapshot
                    .profile
                    .devices
                    .iter()
                    .find(|d| same(d, &tab.device))
                {
                    tab.device.name.clone_from(&current.name);
                }
            }
        }
        for tab in self.windows.iter_mut().flat_map(|w| &mut w.tabs) {
            let multiple = counts.get(&tab.device.address).copied().unwrap_or(0) > 1;
            if tab.multiple != multiple {
                tab.multiple = multiple;
                if matches!(tab.menu, Some(Menu::Screen | Menu::Sizes)) {
                    tab.read_screens();
                }
            }
        }
    }

    pub fn show(&mut self, ctx: &Context, t: Theme, s: &mut Store) -> Option<Device> {
        self.show_windows(ctx, t, s, true, |_| {})
    }

    pub fn show_windows(
        &mut self,
        ctx: &Context,
        t: Theme,
        s: &mut Store,
        preview_root: bool,
        sync_frame: impl Fn(&Context),
    ) -> Option<Device> {
        if !self.is_open() {
            return None;
        }
        self.poll(s);
        let mut files = None;
        let focus = std::mem::take(&mut self.focus).then_some(self.current);
        // Decide once, before drawing. Even when focus changes between
        // viewports only one session may have clipboard and sound enabled.
        let front =
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } as usize;
        if focus.is_none()
            && front != 0
            && let Some(win) = self.windows.iter().find(|win| win.hwnd == front)
        {
            self.current = win.id;
        }
        for window in &mut self.windows {
            if window.id != self.current {
                window.tabs[window.active].select(false);
            }
        }
        for w in 0..self.windows.len() {
            let root = preview_root && w == 0;
            let window = &mut self.windows[w];
            let id = window.id;
            let title = if root || id == 0 {
                SESSION_TITLE.to_owned()
            } else {
                format!("{SESSION_TITLE} · {}", id + 1)
            };
            let size = window
                .initial_size
                .unwrap_or(vec2(1120., 630. + TITLE_HEIGHT));
            let mut action = Action::None;
            let mut draw = |c: &Context| {
                sync_frame(c);
                if let Some(point) = window.position.take() {
                    let scale = c.pixels_per_point();
                    let outer_size = if c.input(|i| i.viewport().maximized == Some(true)) {
                        c.send_viewport_cmd(ViewportCommand::Maximized(false));
                        size
                    } else {
                        c.content_rect().size()
                    };
                    let screen = strip::placement(point, outer_size, scale);
                    c.send_viewport_cmd(ViewportCommand::OuterPosition(screen / scale));
                }
                if focus == Some(id) {
                    c.send_viewport_cmd(ViewportCommand::Minimized(false));
                    c.send_viewport_cmd(ViewportCommand::Focus);
                }
                action = surface::with_title(&title, || {
                    window.draw(c, t, s, self.current == id, &mut self.drag)
                });
            };
            if root {
                draw(ctx);
            } else {
                ctx.show_viewport_immediate(
                    ViewportId::from_hash_of(("MIXR-video", id)),
                    viewport(&title, size.into(), SESSION_MIN),
                    |c, _| draw(c),
                );
            }
            if !matches!(action, Action::None) {
                ctx.request_repaint();
            }
            match action {
                Action::None => {}
                Action::Select(i) => window.activate(i),
                Action::Close(i) => {
                    window.take(i);
                }
                Action::CloseWindow => window.tabs.clear(),
                Action::Files => files = Some(window.tabs[window.active].device.clone()),
                Action::Add => self.add(s, w),
                Action::Reconnect => self.reconnect(s, w),
            }
        }
        self.cleanup();
        if let Some(drag) = &self.drag {
            ctx.request_repaint();
            if drag.released {
                let drag = self.drag.take().unwrap();
                let target = self
                    .windows
                    .iter()
                    .enumerate()
                    .find_map(|(w, win)| win.strip.drop_index(drag.point).map(|i| (w, i)));
                self.transfer(drag.tab, target, drag.point);
                self.cleanup();
            } else {
                drag.preview(ctx, t);
            }
        }
        if preview_root && !self.is_open() && ctx.viewport_id() == ViewportId::ROOT {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        files
    }

    fn transfer(&mut self, id: u64, target: Option<(usize, usize)>, point: Pos2) {
        let Some((w, index)) = self.windows.iter().enumerate().find_map(|(w, win)| {
            win.tabs
                .iter()
                .position(|tab| tab.id == id)
                .map(|index| (w, index))
        }) else {
            return;
        };
        let source = &mut self.windows[w];
        if let Some((dest, slot)) = target {
            let mut tab = source.take(index);
            let slot = if w == dest {
                slot - usize::from(slot > index)
            } else {
                tab.surface = Default::default();
                slot
            };
            let dest = &mut self.windows[dest];
            dest.insert(tab, slot);
            self.current = dest.id;
            self.focus = true;
        } else {
            if source.tabs.len() == 1 {
                source.position = Some(point);
            } else {
                let size = source.strip.size;
                let mut tab = source.take(index);
                tab.surface = Default::default();
                self.push_window(tab, Some(point), Some(size));
            }
        }
    }
}
