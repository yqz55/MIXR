use super::*;
impl Wizard {
    pub fn focus(&self) {
        let focus = match self.page {
            Page::Language => LANG,
            Page::Destination if !self.locked => DEST,
            Page::Options => NAME,
            Page::Folders => FOLDERS,
            Page::Maintain => RESTART,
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
    fn summary(&self) -> String {
        let o = &self.options;
        let t = |zh: &str, en: &str| tr(o.english, zh, en).to_owned();
        let enabled = |v| if v { t("是", "Yes") } else { t("否", "No") };
        let mut lines = vec![
            format!("MIXR {VERSION}   (Windows x64)"),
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
        ];
        if o.display {
            lines.push(String::new());
            lines.push(t("超级屏将安装 Amyuni 虚拟显示驱动及按需服务。厂商仅注明支持 Windows 10，许可包含广告条款。以下为驱动附带的英文许可。","Super Screen installs the Amyuni virtual display driver and an on-demand service. The vendor lists Windows 10 support only. The license includes advertising terms."));
            lines.extend(
                include_str!("../../../licenses/Amyuni.txt")
                    .lines()
                    .map(str::to_owned),
            );
        }
        lines.join("\r\n")
    }
    pub fn show(&mut self, page: Page) {
        self.page = page;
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
                    Some(v)=>format!("{} MIXR {v}\r\n{}",t("当前版本","Installed version"),t("请先退出正在运行的 MIXR。安装向导将保留本机身份和个人设置。","Quit MIXR before continuing. Your device identity and settings will be kept.")),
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
            Page::Options => {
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
                ui.enable(DISPLAY, !self.revoked && self.platform.local_display);
                ui.text(TIP,if self.revoked{t("本机的超级屏许可已撤销，本次安装会保留该设置。","Super Screen permission was revoked on this PC and will stay revoked.")}
                    else if !self.platform.local_display{t("当前会话无法授权显示组件。继续安装会跳过或移除显示服务。如需保留，请从本机控制台安装。","Setup skips or removes the display service in this session. Use the local console to keep it.")}
                    else if self.platform.server{t("虚拟显示驱动尚未在 Windows Server 上验证，建议保持关闭。","The virtual display driver is unverified on Windows Server. We recommend leaving it off. Networking works without it.")}
                    else{t("超级屏可在远程会话中临时创建虚拟显示器。下一步将显示安装说明。","Super Screen can create a temporary virtual monitor for a remote session. You can review the details before installing.")});
            }
            Page::Review => {
                ui.page(&[SUMMARY], true);
                header(
                    t("准备安装 MIXR", "Ready to install MIXR"),
                    if self.options.display {
                        t(
                            "请核对设置，向下滚动阅读驱动许可后单击“同意并安装”。",
                            "Review the settings and scroll down to read the driver license.",
                        )
                    } else {
                        t(
                            "请核对以下设置，确认后单击“安装”。",
                            "Review your choices, then click Install.",
                        )
                    },
                );
                ui.text(SUMMARY, &self.summary());
                ui.send(SUMMARY, EM_SETSEL, 0, 0);
                ui.text(
                    NEXT,
                    if self.options.display {
                        t("同意并安装(&I)", "&Accept && install")
                    } else {
                        t("安装(&I)", "&Install")
                    },
                );
            }
            Page::Working(job) => {
                ui.page(&[INFO, BAR, REPORT], job == Job::Check);
                header(
                    match job {
                        Job::Check => t("正在检查安装条件", "Checking your PC"),
                        Job::Install => t("正在安装 MIXR", "Installing MIXR"),
                        Job::Uninstall => t("正在卸载 MIXR", "Removing MIXR"),
                        _ => t("正在维护 MIXR", "Maintaining MIXR"),
                    },
                    if job == Job::Check {
                        t(
                            "正在验证安装文件和本机环境。",
                            "Verifying setup files and system settings.",
                        )
                    } else {
                        t(
                            "请稍候，操作完成前请勿关闭电脑。",
                            "Please wait. Keep this computer on until setup finishes.",
                        )
                    },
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
                    ui.visible(LAUNCH, true);
                    ui.text(
                        LAUNCH,
                        t("完成后启动 MIXR(&L)", "&Launch MIXR when setup closes"),
                    );
                    ui.check(LAUNCH, true);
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
                    Page::Remove=>t("请先退出 MIXR。本次操作将移除程序和服务，保留个人设置与设备身份。","Quit MIXR first. This removes the app and services, keeping your settings and identity."),
                    Page::Confirm(Job::Restart)=>t("重启组网服务将暂时中断连接。","Restarting the network service briefly interrupts connections."),
                    Page::Confirm(Job::Revoke)=>t("撤销超级屏许可后，升级不会自动恢复该许可。","Once revoked, Super Screen access will not be restored by updates."),
                    _=>t("将移除旧版虚拟显示器并撤销超级屏许可。请确认可以使用实体显示器。","This removes the legacy virtual display and revokes Super Screen access. Make sure a physical monitor is available.")
                });
                ui.text(HELP, "");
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
