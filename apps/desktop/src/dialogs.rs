use crate::*;
use anyhow::{Context as AnyhowContext, Result, ensure};
use mixr_core::BITRATE_KBPS;
use serde_json::{Value, json};
use std::thread::JoinHandle;
pub enum Dialog {
    Capture(Vec<mixr_display::VirtualChoice>, String),
    Rename(Device, String),
    Quality(Device),
    Delete(Device),
    Restore(usize),
    Lock,
    Disable,
    About,
    Address(String, bool),
    Plan,
    Book(Value),
    Confirm(Value, bool),
    Cancel(Value),
    Message(String),
    Wait(JoinHandle<Result<Box<Dialog>>>),
}
fn pending(f: impl FnOnce() -> Result<Dialog> + Send + 'static) -> Dialog {
    Dialog::Wait(std::thread::spawn(move || f().map(Box::new)))
}
fn validate_book(book: &Value) -> Result<()> {
    let prefix = book["Prefix"].as_str().context("无效前缀")?;
    let members = book["Members"].as_array().context("无效名册")?;
    ensure!(
        mixr_core::valid_address(&format!("{prefix}.2"))
            && (1..=253).contains(&members.len())
            && book["Expected"].as_str().is_some_and(|v| !v.is_empty()),
        "地址规划数据无效"
    );
    let mut hosts = std::collections::HashSet::new();
    let mut ids = std::collections::HashSet::new();
    for row in members {
        let host = row["Host"].as_u64().context("无效后缀")?;
        let id = row["ID"].as_str().context("无效证书")?;
        ensure!(
            (2..=254).contains(&host)
                && hosts.insert(host)
                && mixr_core::fingerprint(id)
                && ids.insert(id),
            "每台设备需要不同的证书和 2–254 的后缀"
        );
    }
    Ok(())
}
fn request_plan(rt: Runtime, body: Option<Value>, finalize: bool) -> Dialog {
    pending(move || {
        if let Some(v) = &body {
            if v["Action"] == "apply" {
                validate_book(v)?;
            }
        }
        let book = rt.plan(body.clone())?;
        validate_book(&book)?;
        if finalize {
            rt.refresh();
            let confirm = &body.as_ref().unwrap()["Confirm"];
            if book["PendingConfirm"] == *confirm {
                return Ok(Dialog::Message(
                    "正在等待中继确认，请稍后重新打开规划。".into(),
                ));
            }
            ensure!(
                body.as_ref().unwrap()["Action"] == "cancel" || book["Receipt"] == *confirm,
                "未收到提交回执，请重新读取规划。"
            );
            return Ok(Dialog::Message("地址规划已更新。".into()));
        }
        if let Some(req) = body {
            let plan = &book["Preview"];
            validate_book(plan)?;
            ensure!(
                plan["Expected"] == req["Expected"]
                    && plan["Confirm"].as_str().is_some_and(|v| !v.is_empty())
                    && plan["Action"] == req["Action"],
                "未取得有效预览"
            );
            let rows = book["Members"].as_array().unwrap();
            let proposed = plan["Members"].as_array().unwrap();
            ensure!(
                proposed.len() == rows.len()
                    && rows
                        .iter()
                        .all(|r| proposed.iter().any(|v| v["ID"] == r["ID"])),
                "设备清单已变化"
            );
            Ok(Dialog::Confirm(book, false))
        } else {
            Ok(Dialog::Book(book))
        }
    })
}
fn plan_form(ui: &mut Ui, t: Theme, book: &mut Value) -> Option<Value> {
    let staged = book["PendingPrefix"]
        .as_str()
        .is_some_and(|p| !p.is_empty());
    let mut prefix = book["Prefix"].as_str().unwrap_or("").to_string();
    let may_edit = !staged
        && book["RelayReady"] == true
        && book["Members"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["Planner"] == true);
    ui.horizontal(|ui| {
        ui.label(t.t("私网前缀", "Private network"));
        ui.add_enabled(
            may_edit,
            TextEdit::singleline(&mut prefix)
                .char_limit(11)
                .desired_width(135.),
        );
        ui.label(format!(
            ".0 / 24   ·   {}  {prefix}.1",
            t.t("云中继", "Gateway")
        ));
    });
    if book.get("_prefix").is_none() {
        book["_prefix"] = book["Prefix"].clone();
    }
    book["Prefix"] = json!(prefix);
    let change = book["Prefix"] != book["_prefix"];
    let mut members = vec![];
    ScrollArea::vertical().max_height(280.).show(ui, |ui| {
        Grid::new("plan-grid")
            .striped(true)
            .min_col_width(76.)
            .show(ui, |ui| {
                for col in [
                    t.t("设备", "Device"),
                    t.t("证书", "Certificate"),
                    t.t("登记地址", "Registered IP"),
                    t.t("新后缀", "Host"),
                    t.t("固定", "Reserved"),
                    t.t("上次回报", "Reported IP"),
                ] {
                    ui.label(col);
                }
                ui.end_row();
                for row in book["Members"].as_array_mut().unwrap() {
                    let mut host = row["Host"].as_u64().unwrap_or_default();
                    let mut managed = row["Managed"] == true;
                    ui.add_sized(
                        vec2(120., 24.),
                        Label::new(row["Name"].as_str().unwrap_or_default()).truncate(),
                    );
                    ui.monospace(&row["ID"].as_str().unwrap()[..10]);
                    ui.monospace(row["Current"].as_str().unwrap_or_default());
                    let enabled = !staged && row["Assignable"] == true;
                    if ui
                        .add_enabled(enabled, DragValue::new(&mut host).range(2..=254))
                        .changed()
                    {
                        managed = true;
                    }
                    ui.add_enabled(enabled && !change, Checkbox::without_text(&mut managed));
                    ui.label(row["Applied"].as_str().unwrap_or("—"));
                    ui.end_row();
                    row["Host"] = json!(host);
                    row["Managed"] = json!(managed);
                    members.push(json!({"ID":row["ID"],"Host":host,"Managed":managed||change}));
                }
            });
    });
    if staged {
        if ui
            .button(t.t("取消待切换计划", "Cancel pending plan"))
            .clicked()
        {
            return Some(
                json!({"Action":"cancel","Expected":book["Expected"],"Confirm":book["PendingConfirm"]}),
            );
        }
    } else {
        if ui
            .add_enabled(
                book["CanRollback"] == true,
                Button::new(t.t("恢复上次规划", "Roll back")),
            )
            .clicked()
        {
            return Some(json!({"Action":"rollback","Expected":book["Expected"]}));
        }
        if ui.button(t.t("预览更改", "Preview changes")).clicked() {
            return Some(
                json!({"Action":"apply","Expected":book["Expected"],"Prefix":prefix,"Members":members}),
            );
        }
    }
    None
}
pub fn copy_quality(to: &mut Device, from: &Device) {
    to.bitrate = from.bitrate;
    to.audio.clone_from(&from.audio);
    to.fps = from.fps;
    to.yuv444 = from.yuv444;
    to.hdr = from.hdr;
}
pub(crate) const BITRATE_PRESETS: [(i32, &str, &str); 5] = [
    (5_000, "省流", "Lite"),
    (10_000, "流畅", "Smooth"),
    (20_000, "高清", "HD"),
    (40_000, "超清", "Ultra"),
    (80_000, "极清", "Max"),
];

pub(crate) fn mbps(kbps: i32) -> f64 {
    f64::from(kbps) / 1_000.
}

pub fn quality_summary(d: &Device) -> String {
    format!("{} Mbps · {} FPS", mbps(d.bitrate), d.fps)
}

// The thumb and the active track share one scale in both sound and quality controls.
fn slider_track(
    ui: &Ui,
    t: Theme,
    mut response: Response,
    tick: &mut usize,
    last: usize,
) -> Response {
    let r = response.rect;
    let range = r.left() + 8. ..=r.right() - 8.;
    let before = *tick;
    if let Some(pos) = response.interact_pointer_pos() {
        response.request_focus();
        *tick = remap_clamp(pos.x, range.clone(), 0. ..=last as f32).round() as usize;
    }
    if response.has_focus() {
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                response.id,
                EventFilter {
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
        ui.input(|i| {
            if i.key_pressed(Key::Home) {
                *tick = 0;
            } else if i.key_pressed(Key::End) {
                *tick = last;
            } else {
                *tick = tick
                    .saturating_sub(i.num_presses(Key::ArrowLeft))
                    .saturating_add(i.num_presses(Key::ArrowRight))
                    .min(last);
            }
        });
    }
    if *tick != before {
        response.mark_changed();
    }
    let thumb = pos2(lerp(range, *tick as f32 / last as f32), r.center().y);
    let rail = Rect::from_center_size(r.center(), vec2(r.width(), 5.));
    fill(ui, rail, 3, t.line);
    fill(ui, rail.with_max_x(thumb.x), 3, t.primary);
    if response.has_focus() || response.hovered() {
        dot(ui, thumb, 10., t.soft);
    }
    shadow(ui, Rect::from_center_size(thumb, Vec2::splat(15.)), 8, 1);
    dot(ui, thumb, 7.5, WHITE);
    dot(ui, thumb, 5.5, t.primary);
    response.on_hover_cursor(CursorIcon::ResizeHorizontal)
}

pub(crate) fn level_slider(ui: &mut Ui, t: Theme, fraction: &mut f32) -> Response {
    let mut tick = (fraction.clamp(0., 1.) * 100.).round() as usize;
    let (_, response) =
        ui.allocate_exact_size(vec2(ui.available_width().max(18.), 26.), Sense::drag());
    let response = slider_track(ui, t, response, &mut tick, 100);
    if response.changed() {
        *fraction = tick as f32 / 100.;
    }
    response
        .widget_info(|| WidgetInfo::slider(ui.is_enabled(), tick as f64, t.t("音量", "Volume")));
    response
}

// Give everyday rates more room on a short track. Each arrow press is one step.
fn bitrate_steps() -> impl Iterator<Item = i32> {
    let (min, max) = BITRATE_KBPS.into_inner();
    (min..10_000)
        .step_by(100)
        .chain((10_000..50_000).step_by(500))
        .chain((50_000..100_000).step_by(1_000))
        .chain((100_000..=max).step_by(5_000))
}

pub(crate) fn bitrate_slider(ui: &mut Ui, t: Theme, kbps: &mut i32) -> Response {
    let (min, max) = BITRATE_KBPS.into_inner();
    *kbps = (*kbps).clamp(min, max);
    let last = bitrate_steps().count() - 1;
    let mut tick = bitrate_steps().take_while(|rate| *rate < *kbps).count();
    let reserve = width(ui, "500.000 Mbps", 13.) + 10.;
    let (_, row) = ui.allocate_space(vec2(ui.available_width().max(reserve + 18.), 26.));
    let rail = row.with_max_x(row.right() - reserve);
    let id = Id::new(("bitrate-slider", ui.ctx().viewport_id()));
    let mut response = slider_track(ui, t, ui.interact(rail, id, Sense::drag()), &mut tick, last);
    // Opening the panel must preserve existing rates between ticks, down to 1 Kbps.
    if response.changed() || response.interact_pointer_pos().is_some() {
        let rate = bitrate_steps().nth(tick).unwrap();
        if rate != *kbps {
            *kbps = rate;
            response.mark_changed();
        }
    }
    right(
        ui,
        row.right_center(),
        format!("{} Mbps", mbps(*kbps)),
        13.,
        t.text,
    );
    response.widget_info(|| {
        WidgetInfo::slider(
            ui.is_enabled(),
            mbps(*kbps),
            t.t("自定义码率", "Custom bitrate"),
        )
    });
    response
}

pub fn quality(ui: &mut Ui, t: Theme, d: &mut Device) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.;
        let w = (ui.available_width() - 24.) / BITRATE_PRESETS.len() as f32;
        for (kbps, zh, en) in BITRATE_PRESETS {
            let selected = d.bitrate == kbps;
            let (r, response) = ui.allocate_exact_size(vec2(w, 52.), Sense::click());
            let response = response.on_hover_cursor(CursorIcon::PointingHand);
            let hovered = response.hovered() || response.has_focus();
            let bg = if selected {
                t.soft
            } else if hovered {
                t.hover
            } else {
                t.panel
            };
            panel(
                ui,
                r,
                8,
                bg,
                if selected || hovered {
                    t.primary
                } else {
                    t.line
                },
            );
            center(
                ui,
                r.center() - vec2(0., 9.),
                t.t(zh, en),
                14.,
                if selected { t.primary } else { t.ink },
            );
            center(
                ui,
                r.center() + vec2(0., 10.),
                format!("{} Mbps", mbps(kbps)),
                12.,
                t.muted,
            );
            if response.clicked() {
                d.bitrate = kbps;
            }
        }
    });
    ui.horizontal(|ui| {
        ui.label(t.t("自定义码率", "Custom bitrate"));
        bitrate_slider(ui, t, &mut d.bitrate);
    });
    Grid::new("quality").spacing(vec2(20., 10.)).show(ui, |ui| {
        ui.label(t.t("编码分辨率", "Resolution"));
        ui.label(t.t("跟随被控端", "Match remote display"));
        ui.end_row();
        ui.label(t.t("帧率 (FPS)", "Frame rate (FPS)"));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            for v in [30, 60, 90, 120, 144, 165, 240] {
                ui.selectable_value(&mut d.fps, v, v.to_string());
            }
        });
        ui.end_row();
        ui.label(t.t("声道", "Channels"));
        ui.horizontal(|ui| {
            for v in ["stereo", "5.1", "7.1"] {
                let name = if v == "stereo" {
                    t.t("立体声", "Stereo")
                } else {
                    v
                };
                ui.selectable_value(&mut d.audio, v.into(), name);
            }
        });
        ui.end_row();
    });
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut d.hdr, "HDR");
        ui.checkbox(&mut d.yuv444, t.t("4:4:4 色度采样", "4:4:4 chroma"));
    });
}
impl Workbench {
    fn details(&mut self, ctx: &Context, t: Theme, s: &mut Store, d: Device, anchor: Pos2) {
        if !s.snapshot.profile.devices.iter().any(|v| same(v, &d)) {
            self.menu = None;
            return;
        }
        let ready = s.can_use(&d);
        let size = vec2(302., 264.);
        let origin = pos2(
            (anchor.x - size.x + 14.)
                .clamp(8., (ctx.content_rect().width() - size.x - 12.).max(8.)),
            (anchor.y + 17.)
                .min(ctx.content_rect().height() - size.y - 14.)
                .max(6.),
        );
        let mut selected = None;
        let popup = Area::new(Id::new("device-actions"))
            .order(Order::Foreground)
            .fixed_pos(origin)
            .movable(false)
            .show(ctx, |ui| {
                let (r, _) = ui.allocate_exact_size(size, Sense::hover());
                shadow(ui, r, 13, 6);
                panel(ui, r, 13, t.elev, t.line);
                clipped(
                    ui,
                    rect(r.left() + 18., r.top() + 13., 242., 23.),
                    &d.name,
                    15.,
                    t.ink,
                    true,
                );
                mono(ui, r.min + vec2(18., 49.), &d.address, 14., t.muted);
                let path = match s.route(&d) {
                    None => t.t("设备暂时离线", "Device offline"),
                    Some(_) if !ready => t.t("等待授权", "Waiting for approval"),
                    Some(v) if v.path == "direct" => t.t("P2P 直连", "P2P direct"),
                    Some(_) => t.t("中继", "Relay"),
                };
                label(ui, r.min + vec2(18., 70.), path, 12., t.muted);
                if t.quiet(
                    ui,
                    r.right_top() + vec2(-25., 25.),
                    "X",
                    14.,
                    t.t("关闭菜单", "Close menu"),
                ) {
                    self.menu = None;
                }
                let mut y = r.top() + 85.;
                for (i, (icon, name)) in [
                    ("MonitorCog", t.t("设置别名", "Set alias")),
                    ("Folder", t.t("传输文件", "Transfer files")),
                    ("SlidersHorizontal", t.t("串流画质", "Stream quality")),
                    ("Trash2", t.t("删除设备", "Remove device")),
                ]
                .into_iter()
                .enumerate()
                {
                    if matches!(i, 0 | 2 | 3) {
                        line(ui, pos2(r.left() + 8., y), pos2(r.right() - 8., y), t.line);
                        y += 6.;
                    }
                    let row = rect(r.left() + 8., y, 286., 37.);
                    let interact = touch(ui, row);
                    let enabled = ready || matches!(i, 0 | 2 | 3);
                    if enabled && interact.hovered() {
                        fill(ui, row, 7, t.hover);
                    }
                    let fg = if !enabled {
                        t.hint
                    } else if i == 3 {
                        t.danger
                    } else {
                        t.text
                    };
                    t.icon(ui, icon, row.left_center() + vec2(19., 0.), 17., fg);
                    label(ui, row.left_center() + vec2(39., 0.), name, 14., fg);
                    if i == 2 {
                        let value = quality_summary(&d);
                        clipped(
                            ui,
                            rect(row.left() + 150., y + 3., 129., 31.),
                            &value,
                            12.,
                            t.muted,
                            false,
                        );
                    }
                    if enabled && interact.clicked() {
                        selected = Some(i);
                    }
                    y += 38.;
                }
            });
        if (popup.response.clicked_elsewhere()
            && !ctx.input(|i| {
                i.pointer
                    .hover_pos()
                    .is_some_and(|p| p.distance(anchor) < 20.)
            }))
            || ctx.input(|i| i.raw_scroll_delta.y != 0.)
        {
            self.menu = None;
        }
        let Some(index) = selected else {
            return;
        };
        self.menu = None;
        self.dialog = match index {
            0 => Some(Dialog::Rename(d.clone(), d.name.clone())),
            1 => {
                self.open(s, d, Kind::Files);
                None
            }
            2 => Some(Dialog::Quality(d)),
            _ => Some(Dialog::Delete(d)),
        };
    }
    fn busy(&self, s: &Store, d: Option<&Device>) -> bool {
        self.video.has(d)
            || self
                .files
                .iter()
                .any(|f| d.is_none_or(|v| same(v, &f.device)))
            || s.snapshot
                .visitors
                .iter()
                .any(|v| d.is_none_or(|d| d.address == v.address))
    }
    pub fn dialogs(&mut self, ctx: &Context, t: Theme, s: &mut Store) {
        if let Some((d, p)) = self.menu.clone() {
            self.details(ctx, t, s, d, p);
        }
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        if let Dialog::Plan = dialog {
            dialog = if let Some(rt) = s.runtime.clone() {
                request_plan(rt, None, false)
            } else {
                Dialog::Message(
                    t.t("需要连接登记服务。", "Connect to the enrollment service.")
                        .into(),
                )
            };
        }
        if let Dialog::Wait(job) = &dialog {
            if job.is_finished() {
                let Dialog::Wait(done) = dialog else {
                    unreachable!()
                };
                dialog = match done.join() {
                    Ok(Ok(next)) => *next,
                    Ok(Err(e)) => Dialog::Message(e.to_string()),
                    Err(_) => Dialog::Message("操作失败".into()),
                };
            }
        }
        let mut close = false;
        let mut confirm = false;
        let mut next = None;
        let title = match &dialog {
            Dialog::Capture(..) => t.t("串流采集", "Capture display"),
            Dialog::Rename(..) => t.t("设置别名", "Set alias"),
            Dialog::Quality(_) => t.t("串流画质", "Stream quality"),
            Dialog::Delete(_) => t.t("删除设备", "Remove device"),
            Dialog::Restore(_) => t.t("已删除的设备", "Removed devices"),
            Dialog::Disable => t.t("关闭远程访问", "Disable access"),
            Dialog::Lock => t.t("离开后锁屏", "Lock on disconnect"),
            Dialog::About => t.t("关于 MIXR", "About MIXR"),
            Dialog::Address(..) => t.t("修改本机 IP", "Change IP"),
            Dialog::Plan | Dialog::Book(_) | Dialog::Cancel(_) | Dialog::Confirm(..) => {
                t.t("整网地址规划", "Address plan")
            }
            Dialog::Wait(_) => t.t("正在处理", "Working"),
            Dialog::Message(_) => t.t("提示", "Notice"),
        };
        let shown=Modal::new(Id::new("mixr-modal")).frame(Frame::window(&ctx.style()).inner_margin(24).corner_radius(14).fill(t.elev)).show(ctx,|ui|{
            ui.set_width(if matches!(dialog,Dialog::Book(_)){660.}else{405.});
            ui.spacing_mut().item_spacing=vec2(10.,13.);ui.spacing_mut().interact_size.y=32.;
            ui.label(RichText::new(title).size(23.).strong());ui.add_space(3.);
            let mut ok=true;
            match &mut dialog{Dialog::Capture(options,value)=>{ui.radio_value(value,String::new(),t.t("自动选择","Automatic"));for choice in options.iter().filter(|o|!o.output.temporary){ui.radio_value(value,choice.output.id.clone(),&choice.output.label);}ok=s.snapshot.visitors.is_empty();}
                Dialog::Rename(d,name)=>{ui.monospace(&d.address);ui.label(t.t("显示名称","Display name"));ui.add(TextEdit::singleline(name).char_limit(64).desired_width(f32::INFINITY));ok=!name.trim().is_empty();}
                Dialog::Quality(d)=>quality(ui,t,d),
                Dialog::Delete(d)=>{ui.label(format!("{}  ·  {}",d.name,d.address));ui.label(t.t("从本机清除别名、画质偏好和连接缓存。对方仍保留私网登记和来访权限。","Remove the local alias, settings and cache. Enrollment and access permissions remain in place."));if self.busy(s,Some(d)){ok=false;ui.colored_label(t.danger,t.t("请先关闭相关会话。","Close active sessions first."));}}
                Dialog::Restore(i)=>{
                    ui.label(t.t("重新添加不会恢复已删除的偏好设置。","Restoring a PC does not restore its old preferences."));
                    ScrollArea::vertical().max_height(200.).show(ui,|ui|{
                        for (n,d) in s.snapshot.profile.removed_devices.iter().enumerate().rev(){
                            let name=s.snapshot.peers.iter().find(|p|p.fingerprint==d.fingerprint).map_or(d.address.clone(),|p|format!("{} · {}",p.name,p.address));
                            ui.radio_value(i,n,name);
                        }
                    });ok=*i<s.snapshot.profile.removed_devices.len();
                }
                Dialog::Disable=>{ui.label(t.t("关闭访问会断开当前来访并恢复临时显示设置。","Current visitors will disconnect and temporary display settings will be restored."));}
                Dialog::Lock=>{ui.label(t.t("最后一位访客离开 90 秒后锁定这台电脑。期间有新连接将取消锁定。","Lock 90 seconds after the last visitor disconnects. A new session cancels the countdown."));}
                Dialog::About=>{ui.label(concat!("MIXR ",env!("CARGO_PKG_VERSION")," · Windows x64"));ui.label(t.t("组件来源和许可见安装目录中的 Notices 文件夹。","See the Notices folder in the installation directory for third-party licenses."));}
                Dialog::Address(ip,automatic)=>{
                    ui.checkbox(automatic,t.t("自动分配","Automatic"));
                    ui.add_enabled(!*automatic,TextEdit::singleline(ip).desired_width(f32::INFINITY));
                    ok=(*automatic || mixr_core::valid_address(ip)) && !self.busy(s,None);
                    if !ok{ui.label(t.t("请检查地址，并关闭所有会话。","Check the address and close all sessions."));}
                }
                Dialog::Book(book)=>{
                    if let Some(body)=plan_form(ui,t,book){
                        if body["Action"]=="cancel"{next=Some(Dialog::Cancel(body));}
                        else if let Some(rt)=s.runtime.clone(){next=Some(request_plan(rt,Some(body),false));}
                    }
                }
                Dialog::Confirm(book,checked)=>{
                    let plan=&book["Preview"];
                    ScrollArea::vertical().max_height(240.).show(ui,|ui|{
                        for row in book["Members"].as_array().unwrap(){
                            let new=plan["Members"].as_array().unwrap().iter().find(|v|v["ID"]==row["ID"]).unwrap();
                            let target=format!("{}.{}",plan["Prefix"].as_str().unwrap(),new["Host"]);
                            ui.label(format!("{} · {} → {}   {}",row["Name"].as_str().unwrap_or(""),row["Current"].as_str().unwrap_or(""),target,if new["Managed"]==true{t.t("固定","Reserved")}else{t.t("自动","Automatic")}));
                        }
                    });
                    ui.label(t.t("提交后受影响的设备会短暂断开。请确认目标网段没有冲突。","Affected PCs will disconnect briefly. Verify that the subnet does not overlap other networks."));
                    ui.checkbox(checked,t.t("确认提交以上修改","Confirm changes"));ok=*checked && !self.busy(s,None);
                }
                Dialog::Cancel(_)=>{ui.label(t.t("取消尚未生效的网段切换？","Cancel the pending subnet change?"));}
                Dialog::Wait(_)=>{ui.spinner();}
                Dialog::Message(msg)=>{ui.label(msg.as_str());}
                Dialog::Plan=>{}
            }
            ui.separator();
            ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                let one=matches!(dialog,Dialog::Book(_)|Dialog::About|Dialog::Wait(_)|Dialog::Message(_));
                if !one{
                    let danger=matches!(dialog,Dialog::Delete(_)|Dialog::Disable);
                    confirm=ui.add_enabled(ok,Button::new(RichText::new(t.t("确认","Confirm")).color(t.on)).min_size(vec2(86.,36.)).corner_radius(8).fill(if danger{t.danger}else{t.primary})).clicked();
                }
                close=ui.add(Button::new(if one{t.t("关闭","Close")}else{t.t("取消","Cancel")}).min_size(vec2(86.,36.)).corner_radius(8)).clicked();
            });
        });
        if close || shown.should_close() {
            return;
        }
        if let Some(next) = next {
            self.dialog = Some(next);
            return;
        }
        if !confirm {
            self.dialog = Some(dialog);
            return;
        }
        let mut p = s.snapshot.profile.clone();
        match dialog {
            Dialog::Capture(_, value) => {
                let result = mixr_runtime::vault::home().and_then(|dir| {
                    mixr_runtime::vault::atomic(&dir.join("capture-display"), value.as_bytes())
                });
                if let Err(e) = result {
                    s.notice = e.to_string();
                }
            }
            Dialog::Rename(d, name) => {
                s.change(&d, |v| {
                    v.name = name.trim().into();
                    v.automatic_name = false;
                });
            }
            Dialog::Quality(d) => {
                if !self.video.apply_quality(&d) {
                    s.change(&d, |v| copy_quality(v, &d));
                }
            }
            Dialog::Delete(d) => {
                if !self.busy(s, Some(&d))
                    && p.devices.iter().any(|v| same(v, &d))
                    && p.remove(&d.address).is_ok()
                    && s.save(p)
                    && !s.preview
                    && let Err(error) = files::forget(&d)
                {
                    let message = t.t(
                        "设备已删除，未能清除文件传输偏好。",
                        "Device removed, but file transfer preferences could not be cleared.",
                    );
                    s.notice = format!("{message} {error}");
                }
            }
            Dialog::Restore(i) => {
                if i < p.removed_devices.len() {
                    p.removed_devices.remove(i);
                    if s.save(p) {
                        s.refresh();
                    }
                }
            }
            Dialog::Lock => {
                p.lock_on_leave = true;
                s.save(p);
            }
            Dialog::Disable => {
                p.block_incoming = true;
                s.save(p);
            }
            Dialog::Address(ip, automatic) => {
                if let Some(rt) = &s.runtime {
                    rt.set_address((!automatic).then_some(ip));
                }
            }
            Dialog::Confirm(v, true) => {
                if let Some(rt) = s.runtime.clone() {
                    self.dialog = Some(request_plan(rt, Some(v["Preview"].clone()), true));
                }
            }
            Dialog::Cancel(v) => {
                if let Some(rt) = s.runtime.clone() {
                    self.dialog = Some(request_plan(rt, Some(v), true));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_covers_stream_limits_and_presets() {
        let rates: Vec<_> = bitrate_steps().collect();
        assert_eq!(rates.first(), Some(BITRATE_KBPS.start()));
        assert_eq!(rates.last(), Some(BITRATE_KBPS.end()));
        assert!(rates.windows(2).all(|pair| pair[0] < pair[1]));
        for (kbps, _, _) in BITRATE_PRESETS {
            assert!(rates.contains(&kbps));
        }
        assert_eq!(&rates[..3], &[500, 600, 700]);
        assert_eq!(quality_summary(&Device::default()), "20 Mbps · 60 FPS");
    }

    #[test]
    fn legacy_adaptive_profile_keeps_its_rate_as_a_fixed_target() {
        let d: Device =
            serde_json::from_str(r#"{"AdaptiveBitrate":true,"Bitrate":12345}"#).unwrap();
        assert_eq!(quality_summary(&d), "12.345 Mbps · 60 FPS");
        assert!(
            serde_json::to_value(d)
                .unwrap()
                .get("AdaptiveBitrate")
                .is_none()
        );
    }
}
