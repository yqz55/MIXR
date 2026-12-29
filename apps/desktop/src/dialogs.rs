use crate::*;
use anyhow::{Context as AnyhowContext, Result, ensure};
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
    Game(String, String),
    Address(String, bool),
    Plan,
    Book(Value),
    Confirm(Value, bool),
    Cancel(Value),
    Apps(Device, Vec<String>),
    Quit(Device),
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
pub fn quality(ui: &mut Ui, t: Theme, d: &mut Device) {
    Grid::new("quality").spacing(vec2(25., 14.)).show(ui, |ui| {
        ui.label(t.t("应用名称", "Application"));
        ui.text_edit_singleline(&mut d.app);
        ui.end_row();
        ui.label(t.t("分辨率上限", "Resolution limit"));
        ComboBox::from_id_salt("resolution")
            .selected_text(&d.resolution)
            .width(200.)
            .show_ui(ui, |ui| {
                for value in [
                    "1280x720",
                    "1920x1080",
                    "1920x1200",
                    "2560x1440",
                    "2560x1600",
                    "3440x1440",
                    "3840x2160",
                ] {
                    ui.selectable_value(&mut d.resolution, value.into(), value);
                }
            });
        ui.end_row();
        ui.label(t.t("帧率", "Frame rate"));
        ComboBox::from_id_salt("fps")
            .selected_text(format!("{} FPS", d.fps))
            .width(200.)
            .show_ui(ui, |ui| {
                for v in [30, 60, 90, 120, 144, 165, 240] {
                    ui.selectable_value(&mut d.fps, v, format!("{v} FPS"));
                }
            });
        ui.end_row();
        ui.label(t.t("码率", "Bit rate"));
        ui.add(
            DragValue::new(&mut d.bitrate)
                .range(500..=500000)
                .speed(100.)
                .suffix(" Kbps"),
        );
        ui.end_row();
        ui.label(t.t("声道", "Channels"));
        ComboBox::from_id_salt("audio")
            .selected_text(&d.audio)
            .width(200.)
            .show_ui(ui, |ui| {
                for v in ["stereo", "5.1", "7.1"] {
                    ui.selectable_value(&mut d.audio, v.into(), v);
                }
            });
        ui.end_row();
        ui.checkbox(&mut d.hdr, "HDR");
        ui.checkbox(&mut d.yuv444, t.t("4:4:4 色度采样", "4:4:4 chroma"));
        ui.end_row();
    });
}
impl Workbench {
    fn details(&mut self, ctx: &Context, t: Theme, s: &mut Store, d: Device, anchor: Pos2) {
        if !s.snapshot.profile.devices.iter().any(|v| same(v, &d)) {
            self.menu = None;
            return;
        }
        let ready = s.can_use(&d);
        let size = vec2(302., 378.);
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
                    ("AppWindow", t.t("默认应用", "Default app")),
                    ("SlidersHorizontal", t.t("串流画质", "Stream quality")),
                    ("Gamepad2", t.t("接续游戏", "Resume game")),
                    ("CircleStop", t.t("结束主机游戏", "Stop game")),
                    ("Trash2", t.t("删除设备", "Remove device")),
                ]
                .into_iter()
                .enumerate()
                {
                    if matches!(i, 0 | 2 | 6) {
                        line(ui, pos2(r.left() + 8., y), pos2(r.right() - 8., y), t.line);
                        y += 6.;
                    }
                    let row = rect(r.left() + 8., y, 286., 37.);
                    let interact = touch(ui, row);
                    let enabled = ready || matches!(i, 0 | 3 | 6);
                    if enabled && interact.hovered() {
                        fill(ui, row, 7, t.hover);
                    }
                    let fg = if !enabled {
                        t.hint
                    } else if i == 6 {
                        t.danger
                    } else {
                        t.text
                    };
                    t.icon(ui, icon, row.left_center() + vec2(19., 0.), 17., fg);
                    label(ui, row.left_center() + vec2(39., 0.), name, 14., fg);
                    if i == 2 || i == 3 {
                        let value = if i == 2 {
                            d.app.clone()
                        } else {
                            format!("{} · {} FPS", d.resolution, d.fps)
                        };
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
            2 => Some(if let Some(rt) = s.runtime.clone() {
                pending(move || {
                    let apps: Vec<String> =
                        serde_json::from_str(&rt.request(&d, "mixr-applications", None)?)?;
                    ensure!(
                        apps.len() <= 65 && apps.iter().all(|app| mixr_core::valid_app(app)),
                        "应用列表无效"
                    );
                    Ok(Dialog::Apps(d, apps))
                })
            } else {
                Dialog::Apps(d, vec!["Desktop".into()])
            }),
            3 => Some(Dialog::Quality(d)),
            4 => {
                self.open(s, d, Kind::Playback);
                None
            }
            5 => Some(Dialog::Quit(d)),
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
            Dialog::Game(..) => t.t("登记本机游戏", "Register game"),
            Dialog::Address(..) => t.t("修改本机 IP", "Change IP"),
            Dialog::Plan | Dialog::Book(_) | Dialog::Cancel(_) | Dialog::Confirm(..) => {
                t.t("整网地址规划", "Address plan")
            }
            Dialog::Apps(..) => t.t("默认应用", "Default app"),
            Dialog::Quit(_) => t.t("结束主机游戏", "Stop game"),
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
                Dialog::Quality(d)=>{quality(ui,t,d);ok=mixr_core::valid_app(&d.app);}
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
                Dialog::Game(name,path)=>{
                    ui.label(t.t("游戏名称","Game name"));ui.add(TextEdit::singleline(name).desired_width(f32::INFINITY));
                    ui.label(t.t("本机程序路径","Application path"));ui.horizontal(|ui|{
                        ui.add(TextEdit::singleline(path).desired_width(308.).hint_text("C:\\Games\\Game.exe"));
                        if ui.button(t.t("浏览","Browse")).clicked(){if let Some(p)=pick_exe(){if name.is_empty(){*name=p.file_stem().unwrap_or_default().to_string_lossy().into_owned();}*path=p.to_string_lossy().into_owned();}}
                    });
                    ok=!name.trim().is_empty() && !path.trim().is_empty();
                }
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
                Dialog::Apps(d,apps)=>{ScrollArea::vertical().max_height(240.).show(ui,|ui|{for app in apps{ui.radio_value(&mut d.app,app.clone(),app.as_str());}});}
                Dialog::Quit(d)=>{ui.label(format!("{} · {}",d.name,t.t("确认结束主机游戏？","Stop the game on this PC?")));}
                Dialog::Wait(_)=>{ui.spinner();}
                Dialog::Message(msg)=>{ui.label(msg.as_str());}
                Dialog::Plan=>{}
            }
            ui.separator();
            ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                let one=matches!(dialog,Dialog::Book(_)|Dialog::About|Dialog::Wait(_)|Dialog::Message(_));
                if !one{
                    let danger=matches!(dialog,Dialog::Delete(_)|Dialog::Quit(_)|Dialog::Disable);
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
            Dialog::Quality(d) | Dialog::Apps(d, _) => {
                s.change(&d, |v| {
                    v.app = d.app.clone();
                    v.bitrate = d.bitrate;
                    v.resolution = d.resolution.clone();
                    v.audio = d.audio.clone();
                    v.fps = d.fps;
                    v.yuv444 = d.yuv444;
                    v.hdr = d.hdr;
                });
            }
            Dialog::Delete(d) => {
                if !self.busy(s, Some(&d))
                    && p.devices.iter().any(|v| same(v, &d))
                    && p.remove(&d.address).is_ok()
                {
                    s.save(p);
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
            Dialog::Game(name, path) => {
                if let Some(rt) = &s.runtime {
                    if let Err(e) = rt.register(name, path) {
                        s.notice = e.to_string();
                    }
                }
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
            Dialog::Quit(d) => {
                if let Some(rt) = s.runtime.clone() {
                    self.dialog = Some(pending(move || {
                        rt.request(&d, "mixr-stop-application", None)?;
                        Ok(Dialog::Message("已请求结束游戏。".into()))
                    }));
                }
            }
            _ => {}
        }
    }
}

fn pick_exe() -> Option<PathBuf> {
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let mut buf = [0u16; 4096];
    let mut picker = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: windows_sys::core::w!("Windows\0*.exe\0"),
        lpstrFile: buf.as_mut_ptr(),
        nMaxFile: 4096,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut picker) } == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(
        buf.split(|u| *u == 0).next()?,
    )))
}
