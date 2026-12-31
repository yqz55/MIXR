use super::*;

const BACKUPS: &str = r"%ProgramData%\MIXR-System\Backups";

fn audio_notice(audio: AudioSetup, english: bool) -> Option<&'static str> {
    let t = |zh: &'static str, en: &'static str| tr(english, zh, en);
    Some(match (audio.reboot_required, audio.audio_unavailable) {
        (true, true) => t(
            "Windows 音频服务不可用。请恢复服务并重启电脑，再使用 Mixr 虚拟设备。",
            "Windows Audio is unavailable. Restore the service and restart this PC to use Mixr Virtual Device.",
        ),
        (false, true) => t(
            "Windows 音频服务不可用。请恢复服务后再使用 Mixr 虚拟设备。",
            "Windows Audio is unavailable. Restore the service to use Mixr Virtual Device.",
        ),
        (true, false) if audio.defaults_warning => t(
            "请重启电脑启用 Mixr 虚拟设备。未能确保恢复原设置，请检查 Windows 默认输入和输出。",
            "Restart this PC to enable Mixr Virtual Device. Check your default input and output in Windows Sound settings.",
        ),
        (false, false) if audio.defaults_warning => t(
            "未能确认原音频设备已恢复。请检查 Windows 声音设置中的默认输入和输出。",
            "Setup could not verify audio restoration. Check your default input and output in Windows Sound settings.",
        ),
        (true, false) if audio.names_pending => t(
            "请重启电脑启用 Mixr 虚拟设备。MIXR 下次启动时会重试设置设备名称。",
            "Restart this PC to enable Mixr Virtual Device. MIXR will retry naming the devices at launch.",
        ),
        (true, false) => t(
            "请在方便时重启电脑，让 Mixr 虚拟设备生效。",
            "Restart this PC when convenient to finish enabling Mixr Virtual Device.",
        ),
        (false, false) if audio.names_pending => t(
            "Mixr 虚拟设备可能仍显示原厂名称。MIXR 下次启动时会重试设置设备名称。",
            "Mixr Virtual Device may still show the original name. MIXR will retry naming the devices at launch.",
        ),
        (false, false) => return None,
    })
}

#[test]
fn audio_warnings_keep_the_requested_language_and_restart_instructions() {
    for en in [false, true] {
        let mut audio = AudioSetup::default();
        assert_eq!(audio_notice(audio, en), None);
        audio.names_pending = true;
        for restart in [true, false] {
            audio.reboot_required = restart;
            audio.defaults_warning = false;
            let naming = audio_notice(audio, en).unwrap();
            assert!(naming.contains(tr(en, "重试", "retry")));
            assert_eq!(naming.contains(tr(en, "重启电脑", "Restart")), restart);
            audio.defaults_warning = true;
            let defaults = audio_notice(audio, en).unwrap();
            assert!(defaults.contains(tr(en, "默认输入和输出", "default input and output")));
            assert_eq!(defaults.contains(tr(en, "重启电脑", "Restart")), restart);
        }
        audio.audio_unavailable = true;
        assert!(audio_notice(audio, en).unwrap().contains(tr(
            en,
            "恢复服务",
            "Restore the service"
        )));
    }
}

impl Options {
    fn registering_new_device(&self) -> bool {
        self.enrollment
            .is_some_and(|plan| plan.unconfirmed().requires_confirmation())
    }
}
impl Wizard {
    pub fn focus(&self) {
        let focus = match self.page {
            Page::Language => LANG,
            Page::Destination if !self.locked => DEST,
            Page::Options => NAME,
            Page::ConfirmEnrollment(_) => NEW_DEVICE,
            Page::Review => SUMMARY,
            Page::Folders => FOLDERS,
            Page::Maintain => RESTART,
            Page::Working(Job::Check) => CANCEL,
            Page::Working(_) => REPORT,
            Page::Remove | Page::Confirm(_) => CANCEL,
            Page::Failure(_) => BACK,
            _ => NEXT,
        };
        self.ui.focus(focus);
        if focus == DEST || focus == NAME {
            self.ui.send(focus, EM_SETSEL, 0, -1);
        }
    }
    fn review(&self) {
        let o = &self.options;
        let t = |zh: &str, en: &str| tr(o.english, zh, en).to_owned();
        let enabled = |v| if v { t("是", "Yes") } else { t("否", "No") };
        let mut lines = vec![
            format!("MIXR {VERSION}   (Windows x64)"),
            t(
                "安装时将自动关闭 MIXR，当前会话和文件传输会中断。请先保存工作。",
                "Save your work first. Setup closes MIXR and interrupts sessions and file transfers.",
            ),
            t(
                "向导会复用已有的 VB-CABLE。若未安装，将自动安装并启用 VB-CABLE，显示为「Mixr 虚拟设备」。可能需要重启电脑。",
                "Setup reuses an existing VB-CABLE or installs and enables it as Mixr Virtual Device. A restart may be needed.",
            ),
            t(
                "只有你在会话中主动开启转发时，MIXR 才会采集并转发本机麦克风。",
                "MIXR captures your microphone only when you enable forwarding in a session.",
            ),
            t(
                "转发期间会临时切换被控端的默认输入。选择「仅在主控端播放」会临时静音被控端的默认输出。",
                "Forwarding temporarily switches the host's default input. Listening only on the controller temporarily mutes the host's default output.",
            ),
        ];
        if o.display {
            lines.push(t(
                "超级屏使用 Amyuni 虚拟显示驱动，许可包含广告条款。",
                "Super Screen uses the Amyuni display driver. Its license allows ads.",
            ));
        }
        if o.registering_new_device() {
            lines.extend([
                t("作为新设备登记","Register as a new device"),
                t("安装前将备份现有资料。原设备会保留在名册中，新设备的私网 IP 可能不同。",
                  "Existing data will be backed up. The old device stays on the roster. The new device may get a different private IP."),
                BACKUPS.to_owned(),
            ]);
        }
        lines.extend([
            String::new(),
            format!("{}    {}", t("安装位置", "Destination"), o.path),
            format!("{}    {}", t("设备名称", "Device name"), o.name),
            format!(
                "{}    {}",
                t("创建桌面快捷方式", "Desktop shortcut"),
                enabled(o.shortcut)
            ),
            format!(
                "{}    {}",
                t("允许已授权设备来访", "Incoming access"),
                enabled(o.access)
            ),
            format!(
                "{}    {}",
                t("安装超级屏组件", "Super Screen"),
                enabled(o.display)
            ),
            String::new(),
            t(
                "安装程序将登记本机或核对已有设备身份，配置开机组网服务，并在登录后自动启动 MIXR。",
                "Setup will register this PC or verify its existing identity, configure the network service to start at boot, and launch MIXR at sign-in.",
            ),
            t(
                "允许来访时，已授权的电脑可远程控制本机、传输文件和串流游戏。",
                "When incoming access is enabled, authorized devices can control this PC, transfer files and stream games.",
            ),
        ]);
        // Keep all terms in one scrollable document. Native edits index UTF-16
        // characters, so a section jump also works with non-ASCII device names.
        let ui = &self.ui;
        let mut text = String::new();
        ui.send(SECTION, CB_RESETCONTENT, 0, 0);
        let mut section = |label: &str, contents: &str| {
            let index = ui.add_string(SECTION, CB_ADDSTRING, label);
            ui.send(
                SECTION,
                CB_SETITEMDATA,
                index as usize,
                text.encode_utf16().count() as isize,
            );
            for line in contents.lines() {
                text.push_str(line);
                text.push_str("\r\n");
            }
            text.push_str("\r\n");
        };
        section(
            &t(
                "安装摘要与重要提示",
                "Setup summary and important information",
            ),
            &lines.join("\n"),
        );
        lines.clear();
        lines.extend([
            t(
                "Mixr 虚拟设备所用的 VB-CABLE 驱动许可",
                "VB-CABLE driver license for Mixr Virtual Device",
            ),
            t(
                "VB-CABLE 由 VB-Audio 提供，属于捐赠软件，欢迎捐赠。www.vb-cable.com",
                "VB-CABLE by VB-Audio is donationware. Donations welcome. www.vb-cable.com",
            ),
            t(
                "专业用途请参阅 https://vb-audio.com/Services/licensing.htm",
                "For professional use, see https://vb-audio.com/Services/licensing.htm",
            ),
        ]);
        lines.push(mixr_setup::cable_license());
        section(&lines[0], &lines.join("\n"));
        if o.display {
            section(
                &t(
                    "Amyuni 虚拟显示驱动许可",
                    "Amyuni virtual display driver license",
                ),
                &format!(
                    "{}\n{}",
                    t(
                        "超级屏将安装 Amyuni 虚拟显示驱动及按需服务。厂商仅注明支持 Windows 10，许可包含广告条款。",
                        "Super Screen installs the Amyuni virtual display driver and an on-demand service. The vendor lists Windows 10 support only. The license includes advertising terms."
                    ),
                    include_str!("../../../licenses/Amyuni.txt")
                ),
            );
        }
        section(
            &t("Wintun 网络驱动许可", "Wintun network driver license"),
            concat!(
                "Wintun\n",
                include_str!("../../../network/drivers/wintun/LICENSE.txt")
            ),
        );
        section(
            "MIXR (AGPL-3.0-only)",
            concat!(
                "MIXR (AGPL-3.0-only)\n",
                include_str!("../../../licenses/AGPL-3.0.txt")
            ),
        );
        ui.text(SUMMARY, &text);
        ui.send(SECTION, CB_SETCURSEL, 0, 0);
        self.jump_to_section();
    }
    pub fn jump_to_section(&self) {
        let ui = &self.ui;
        let index = ui.send(SECTION, CB_GETCURSEL, 0, 0);
        let pos = ui.send(SECTION, CB_GETITEMDATA, index as usize, 0);
        if pos >= 0 {
            ui.send(SUMMARY, EM_SETSEL, pos as usize, pos);
            let line = ui.send(SUMMARY, EM_LINEFROMCHAR, pos as usize, 0);
            let first = ui.send(SUMMARY, EM_GETFIRSTVISIBLELINE, 0, 0);
            ui.send(SUMMARY, EM_LINESCROLL, 0, line - first);
        }
    }
    pub fn show(&mut self, page: Page) {
        self.page = page;
        if page == Page::Options {
            self.options.info = None;
        }
        if matches!(page, Page::Options | Page::ConfirmEnrollment(_)) {
            self.options.enrollment = None;
            self.ui.check(NEW_DEVICE, false);
        }
        let en = self.options.english;
        self.ui.language(en);
        let ui = &self.ui;
        let t = |zh: &'static str, en_text: &'static str| tr(en, zh, en_text);
        ui.text(0, t("MIXR 安装向导", "MIXR Setup"));
        ui.text(BACK, t("< 上一步(&B)", "< &Back"));
        ui.text(NEXT, t("下一步(&N) >", "&Next >"));
        ui.text(CANCEL, t("取消", "Cancel"));
        ui.text(NOTE, &format!("MIXR  {VERSION}    ·    Windows x64"));
        ui.enable(NEXT, true);
        ui.enable(
            BACK,
            matches!(
                page,
                Page::Destination
                    | Page::Folders
                    | Page::Options
                    | Page::ConfirmEnrollment(_)
                    | Page::Review
                    | Page::Confirm(_)
                    | Page::Failure(_)
            ),
        );
        let header = |a: &str, b: &str| {
            ui.text(TITLE, a);
            ui.text(SUB, b)
        };
        match page {
            Page::Language => {
                ui.page(&[INTRO, LABEL, LANG, HELP], true);
                header(
                    t("欢迎使用 MIXR 安装向导", "Welcome to MIXR Setup"),
                    t(
                        "选择安装语言，然后单击“下一步”。",
                        "Choose your language, then click Next.",
                    ),
                );
                let info=match self.previous.as_deref(){
                    Some(v) if version(v)>version(VERSION)=>{
                        ui.enable(NEXT,false);
                        format!("{} {v}   {}",t("已安装更高版本","A newer version is installed"),t("请使用相同或更高版本的安装包。","Use the same or a newer installer."))
                    },
                    Some(v)=>format!("{} MIXR {v}\r\n{}",t("当前版本","Installed version"),t("确认安装后，向导将自动关闭 MIXR。请先保存工作，等待文件传输完成。","Setup will close MIXR after you confirm. Save your work and let file transfers finish first.")),
                    None=>t("本向导将帮助你在这台电脑上安装 MIXR。\r\n安装过程中需要联网，以便将这台电脑加入你的私人网络。","This wizard will install MIXR on this computer.\r\nAn internet connection is required to join your private network.").into()
                };
                ui.text(INTRO, &info);
                ui.text(LABEL, t("安装语言(&L)", "Setup &language"));
                ui.send(LANG, CB_SETCURSEL, self.language, 0);
                ui.text(HELP,if self.preview{t("安装预览。此模式不会登记设备或更改系统设置。","Preview only. No devices will be registered or settings changed.")}
                    else if option_env!("MIXR_TICKET_EXPIRES")==Some("0"){
                        t("个人版安装包包含永久登记授权。仅限自己的设备使用，请勿公开分享。","This personal installer contains a permanent registration grant. Keep it private and use it only on your own devices.")}
                    else if option_env!("MIXR_TICKET_EXPIRES").is_some(){t("个人安装包仅供自有设备使用。","Use this installer only on your own devices.")}
                    else{t("此安装包用于已登记电脑的升级与修复。","This installer updates or repairs registered PCs.")});
            }
            Page::Destination => {
                ui.page(&[INFO, DEST, BROWSE, HELP], true);
                header(
                    t("选择安装位置", "Choose installation folder"),
                    t(
                        "选择 MIXR 程序文件的安装目录。",
                        "Choose where to install the MIXR application files.",
                    ),
                );
                ui.text(
                    INFO,
                    if self.locked {
                        t(
                            "升级或修复将沿用本机的安装目录。",
                            "Setup will use the existing installation folder.",
                        )
                    } else {
                        t(
                            "可以直接输入完整路径，或单击“浏览”选择其他位置。",
                            "Enter a full path or click Browse to select another location.",
                        )
                    },
                );
                ui.text(DEST, &self.options.path);
                ui.send(DEST, EM_SETREADONLY, self.locked as usize, 0);
                ui.text(BROWSE, t("浏览(&R)…", "B&rowse…"));
                ui.enable(BROWSE, !self.locked);
                ui.text(HELP,t("请选择本地固定磁盘上的独立文件夹。\r\n系统服务将安装在受 Windows 保护的程序目录中。","Choose a dedicated folder on a local fixed drive.\r\nSystem services are installed in the protected Program Files folder."));
            }
            Page::Folders => {
                ui.page(&[CURRENT, UP, FOLDERS, SELECT], true);
                header(
                    t("浏览文件夹", "Browse folders"),
                    t(
                        "双击打开文件夹。选用当前目录时将自动补上 MIXR 文件夹名。",
                        "Double-click to open a folder. Setup adds the MIXR folder name if needed.",
                    ),
                );
                ui.text(UP, t("上一级(&U)", "&Up"));
                ui.text(SELECT, t("使用当前目录(&S)", "&Use current folder"));
                ui.text(NEXT, t("打开(&O)", "&Open"));
            }
            Page::Options | Page::Working(Job::Check) => {
                let checking = page == Page::Working(Job::Check);
                ui.page(&[INFO, NAME, SHORTCUT, ACCESS, DISPLAY, TIP], true);
                header(
                    t("选择安装选项", "Choose setup options"),
                    t(
                        "设置设备名称，并选择需要的功能。",
                        "Name this device and choose the features to install.",
                    ),
                );
                ui.text(INFO, t("设备名称", "Device name"));
                ui.text(NAME, &self.options.name);
                ui.text(
                    SHORTCUT,
                    t("创建桌面快捷方式(&S)", "Create a desktop &shortcut"),
                );
                ui.text(
                    ACCESS,
                    t(
                        "允许已授权的电脑远程访问本机和传输文件(&A)",
                        "&Allow remote access and file transfers from authorized PCs",
                    ),
                );
                ui.text(
                    DISPLAY,
                    t(
                        "安装超级屏服务和虚拟显示驱动(&V)",
                        "Install Super Screen and the &virtual display driver",
                    ),
                );
                ui.check(SHORTCUT, self.options.shortcut);
                ui.check(ACCESS, self.options.access);
                ui.check(DISPLAY, self.options.display);
                for id in [NAME, SHORTCUT, ACCESS, NEXT] {
                    ui.enable(id, !checking);
                }
                ui.enable(
                    DISPLAY,
                    !checking && !self.revoked && self.platform.local_display,
                );
                ui.text(TIP,if checking{t("正在检查设备身份、安装文件和可用空间。检查后可阅读许可并确认安装。","Checking device identity, setup files and disk space. You can then review the licenses and confirm installation.")}
                    else if self.revoked{t("本机的超级屏许可已撤销，本次安装会保留该设置。","Super Screen permission was revoked on this PC and will stay revoked.")}
                    else if !self.platform.local_display{t("当前会话无法授权显示组件。继续安装会跳过或移除显示服务。如需保留，请从本机控制台安装。","Setup skips or removes the display service in this session. Use the local console to keep it.")}
                    else if self.platform.server{t("虚拟显示驱动尚未在 Windows Server 上验证，建议保持关闭。","The virtual display driver is unverified on Windows Server. We recommend leaving it off. Networking works without it.")}
                    else{t("超级屏可在远程会话中临时创建虚拟显示器。下一步将显示安装说明。","Super Screen can create a temporary virtual monitor for a remote session. You can review the details before installing.")});
            }
            Page::ConfirmEnrollment(_) => {
                ui.page(&[INTRO, NOTICE, NEW_DEVICE, TIP], true);
                header(
                    t("确认设备身份", "Confirm device identity"),
                    t(
                        "未找到原设备证书，请选择是否使用个人授权重新登记。",
                        "An existing MIXR service was found without its device certificate.",
                    ),
                );
                ui.text(INTRO,t(
                    "如需保留原设备身份，请取消安装，用原 Windows 账户恢复设备证书后再试。取消不会更改现有服务。",
                    "To keep this identity, cancel setup and restore the MIXR certificate under the original Windows account. Cancelling leaves the service unchanged."
                ));
                ui.text(NOTICE,t(
                    "新设备的私网 IP 可能改变。原设备会保留在名册中。",
                    "Your personal installer can register a new identity. The private IP may change and the old device will stay on the roster."
                ));
                ui.text(
                    NEW_DEVICE,
                    t("作为新设备登记(&R)", "&Register as a new device"),
                );
                ui.text(
                    TIP,
                    &format!(
                        "{}\r\n{BACKUPS}",
                        t(
                            "确认安装后，向导将先把现有资料备份到以下目录。",
                            "After you confirm installation, setup will first save a backup in"
                        )
                    ),
                );
                ui.enable(NEXT, false);
            }
            Page::Review => {
                ui.page(&[SECTION, SUMMARY], true);
                header(
                    t("核对安装设置与许可", "Review setup and licenses"),
                    if self.options.display {
                        "MIXR (AGPL-3.0-only)   ·   VB-CABLE   ·   Amyuni   ·   Wintun"
                    } else {
                        "MIXR (AGPL-3.0-only)   ·   VB-CABLE   ·   Wintun"
                    },
                );
                self.review();
                ui.text(NEXT, t("同意并安装(&I)", "&Accept && install"));
            }
            Page::Working(job) => {
                ui.page(&[INFO, BAR, REPORT], false);
                header(
                    match job {
                        Job::Install => t("正在安装 MIXR", "Installing MIXR"),
                        Job::Uninstall => t("正在卸载 MIXR", "Removing MIXR"),
                        _ => t("正在维护 MIXR", "Maintaining MIXR"),
                    },
                    t(
                        "请稍候，操作完成前请勿关闭电脑。",
                        "Please wait. Keep this computer on until setup finishes.",
                    ),
                );
                ui.text(INFO, t("正在准备…", "Preparing…"));
                ui.text(REPORT, "");
                ui.send(BAR, PBM_SETPOS, 0, 0);
                ui.enable(NEXT, false);
            }
            Page::Failure(job) => {
                ui.page(&[SUMMARY], true);
                header(
                    t("未能完成操作", "Setup could not finish"),
                    t(
                        "请根据下面的信息解决问题，然后重试。",
                        "Resolve the issue below, then try again.",
                    ),
                );
                ui.text(SUMMARY, &self.details);
                ui.text(NEXT, t("重试(&R)", "&Retry"));
                if job == Job::Check {
                    ui.text(BACK, t("< 返回选项", "< &Options"))
                }
            }
            Page::Done(job) => {
                ui.page(&[INTRO], true);
                header(
                    match job {
                        Job::Install => t("MIXR 安装完成", "MIXR has been installed"),
                        Job::Uninstall => t("MIXR 已卸载", "MIXR has been removed"),
                        _ => t("维护完成", "Maintenance complete"),
                    },
                    t("单击“完成”退出向导。", "Click Finish to close the wizard."),
                );
                if job == Job::Install {
                    let text = if self.preview {
                        t(
                            "预览已完成。未修改这台电脑。",
                            "Preview complete. No changes were made.",
                        )
                    } else if self.online {
                        t(
                            "设备已登记，私人网络已连接。",
                            "Device registered and connected to the private network.",
                        )
                    } else {
                        t(
                            "设备已登记，正在连接私人网络。",
                            "Device registered. Connecting to the private network.",
                        )
                    };
                    ui.text(INTRO, &format!("{text}\r\n{}", self.options.path));
                    if let Some(notice) = audio_notice(self.audio, en) {
                        ui.visible(NOTICE, true);
                        ui.text(NOTICE, notice);
                    }
                    ui.visible(LAUNCH, true);
                    ui.text(
                        LAUNCH,
                        t("完成后启动 MIXR(&L)", "&Launch MIXR when setup closes"),
                    );
                    ui.check(LAUNCH, true);
                    if self.options.registering_new_device() {
                        ui.visible(HELP, true);
                        let label = if self.preview {
                            t(
                                "预览中的备份目录（未写入文件）",
                                "Backup folder in preview (no files written)",
                            )
                        } else {
                            t(
                                "已作为新设备登记。原有资料的备份目录",
                                "Registered as a new device. Existing data was backed up to",
                            )
                        };
                        ui.text(HELP, &format!("{label}\r\n{BACKUPS}"));
                    }
                } else {
                    ui.text(
                        INTRO,
                        match job {
                            Job::Uninstall => t(
                                "本机设置和设备身份已保留。",
                                "Your settings and device identity have been kept.",
                            ),
                            Job::Restart => {
                                t("组网服务已重新启动。", "The network service was restarted.")
                            }
                            Job::Revoke => {
                                t("已撤销超级屏许可。", "Super Screen access was revoked.")
                            }
                            _ => t(
                                "已移除旧版虚拟显示设备。",
                                "The legacy virtual display was removed.",
                            ),
                        },
                    );
                }
                ui.text(NEXT, t("完成(&F)", "&Finish"));
                ui.visible(BACK, false);
                ui.visible(CANCEL, false);
            }
            Page::Maintain => {
                ui.page(&[INFO, RESTART, REVOKE], true);
                header(
                    t("MIXR 本机维护", "MIXR maintenance"),
                    t("请选择需要执行的操作。", "Select a maintenance task."),
                );
                ui.text(
                    INFO,
                    t(
                        "请先保存工作并结束远程会话。",
                        "Save your work and end active sessions first.",
                    ),
                );
                ui.text(RESTART, t("重启组网服务", "Restart the network service"));
                ui.text(
                    REVOKE,
                    t("撤销超级屏许可", "Revoke Super Screen permission"),
                );
                ui.visible(REMOVE_OLD, self.legacy);
                ui.text(
                    REMOVE_OLD,
                    t("移除旧版显示设备", "Remove the legacy display"),
                );
                ui.text(NEXT, t("关闭", "Close"));
                ui.visible(CANCEL, false);
                ui.visible(BACK, false);
            }
            Page::Remove | Page::Confirm(_) => {
                ui.page(&[INTRO, HELP], true);
                let remove = page == Page::Remove;
                header(
                    if remove {
                        t("卸载 MIXR", "Uninstall MIXR")
                    } else {
                        t("确认维护操作", "Confirm maintenance")
                    },
                    t("继续前请先保存工作。", "Save your work before continuing."),
                );
                ui.text(INTRO,match page{
                    Page::Remove=>t("向导将自动关闭 MIXR，中断当前会话和文件传输。卸载会移除程序和服务，保留个人设置与设备身份。","Setup will close MIXR, interrupt sessions and file transfers and remove the app and services. Your settings and identity will be kept."),
                    Page::Confirm(Job::Restart)=>t("重启组网服务将暂时中断连接。","Restarting the network service briefly interrupts connections."),
                    Page::Confirm(Job::Revoke)=>t("撤销超级屏许可后，升级不会自动恢复该许可。","Once revoked, Super Screen access will not be restored by updates."),
                    _=>t("将移除旧版虚拟显示器并撤销超级屏许可。请确认可以使用实体显示器。","This removes the legacy virtual display and revokes Super Screen access. Make sure a physical monitor is available.")
                });
                ui.text(
                    HELP,
                    if remove {
                        t(
                            "卸载会保留共享的 VB-CABLE 驱动，并尝试恢复由 MIXR 设置的设备名称。",
                            "Setup keeps the shared VB-CABLE driver and tries to restore any device names changed by MIXR.",
                        )
                    } else {
                        ""
                    },
                );
                ui.text(
                    NEXT,
                    if remove {
                        t("确认卸载", "Uninstall")
                    } else {
                        t("确认", "Confirm")
                    },
                );
            }
        }
        self.focus();
    }
}
