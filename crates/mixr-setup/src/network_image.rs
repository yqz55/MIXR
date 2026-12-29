//! The protected service directory is independent of the desktop install path.
//! Older packages registered the same SCM service using a different file name.
//! Keep its existing ImagePath and ACL and replace the binary transactionally.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::path::{Path, PathBuf};
use windows_service::service::{ServiceConfig, ServiceStartType, ServiceType};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum NetworkImage {
    Current,
    Legacy,
}
impl NetworkImage {
    pub const ALL: [Self; 2] = [Self::Current, Self::Legacy];

    pub fn name(self) -> &'static str {
        match self {
            Self::Current => "MIXR.NetworkService.exe",
            Self::Legacy => "mixr-net.exe",
        }
    }
    pub fn path(self, dir: &Path) -> PathBuf {
        dir.join(self.name())
    }

    pub fn identify(dir: &Path, cfg: &ServiceConfig) -> Result<Self> {
        ensure!(
            cfg.service_type == ServiceType::OWN_PROCESS,
            "MIXRNetwork 服务类型不匹配，未更改已有服务。"
        );
        ensure!(
            cfg.start_type == ServiceStartType::AutoStart,
            "MIXRNetwork 未配置为自动启动，未更改已有服务。"
        );
        ensure!(
            cfg.account_name
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("LocalSystem")),
            "MIXRNetwork 服务账户不是 LocalSystem，未更改已有服务。"
        );
        // QUERY_SERVICE_CONFIGW returns the complete command line. Match the
        // entire quoted path, never a basename, registry-supplied path, or suffix.
        // The service entry point requires exactly one lowercase 'service' argument.
        let exe = cfg
            .executable_path
            .to_str()
            .and_then(|cmd| cmd.strip_suffix("\" service"))
            .and_then(|cmd| cmd.strip_prefix('"'))
            .context("MIXRNetwork 启动命令格式或参数不匹配，未更改已有服务。")?;
        Self::ALL
            .into_iter()
            .find(|image| image.path(dir).as_os_str().eq_ignore_ascii_case(exe))
            .context("MIXRNetwork 的程序路径不属于已知 MIXR 版本，未更改已有服务。")
    }

    /// The caller reads the protected record and checks the owner SID first.
    /// Never turn a field from that record into an arbitrary privileged path.
    pub fn resolve(observed: Option<Self>, record: Option<&Value>) -> Result<Self> {
        let Some(r) = record else {
            ensure!(observed.is_none(), "无法核实已有网络服务的所有者。");
            return Ok(Self::Current);
        };
        let bound = match r.get("networkImage") {
            Some(value) => Self::ALL
                .into_iter()
                .find(|i| value.as_str() == Some(i.name()))
                .context("本机登记记录中的网络服务文件名无效。")?,
            // Rust <= 0.5.2 only created the current service. Older C# records
            // predate this field. Their service name is determined by SCM.
            None if r["rustVersion"].is_string() => Self::Current,
            None => observed.unwrap_or(Self::Current),
        };
        ensure!(
            observed.is_none_or(|image| image == bound),
            "MIXRNetwork 的程序路径与本机登记记录不一致，未更改已有服务。"
        );
        Ok(bound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use windows_service::service::ServiceErrorControl;
    const BIN: &str = r"C:\Program Files\MIXR Network";
    const SERVER_2025: &str = r#""C:\Program Files\MIXR Network\mixr-net.exe" service"#;
    const CURRENT: &str = r#""C:\Program Files\MIXR Network\MIXR.NetworkService.exe" service"#;
    fn fixture(cmd: &str) -> ServiceConfig {
        ServiceConfig {
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: cmd.into(),
            load_order_group: None,
            tag_id: 0,
            dependencies: vec![],
            account_name: Some("LocalSystem".into()),
            display_name: "MIXR Private Network".into(),
        }
    }
    #[test]
    fn server_2025_legacy_command_and_current_command() -> Result<()> {
        use NetworkImage::*;
        for (cmd, image) in [(SERVER_2025, Legacy), (CURRENT, Current)] {
            let found = NetworkImage::identify(Path::new(BIN), &fixture(cmd))?;
            assert_eq!(found, image);
            let csharp = json!({"owner":"S-1-5-21-1","application":"old"});
            assert_eq!(NetworkImage::resolve(Some(found), Some(&csharp))?, image);
            let upgraded = json!({"rustVersion":"0.5.3","networkImage":found.name()});
            assert_eq!(NetworkImage::resolve(Some(found), Some(&upgraded))?, image);
            assert_eq!(NetworkImage::resolve(None, Some(&upgraded))?, image);
            assert!(NetworkImage::resolve(Some(found), None).is_err());
        }
        assert_eq!(NetworkImage::resolve(None, None)?, Current);
        let v2 = json!({"rustVersion":"0.5.2"});
        assert_eq!(NetworkImage::resolve(Some(Current), Some(&v2))?, Current);
        assert!(NetworkImage::resolve(Some(Legacy), Some(&v2)).is_err());
        let rebound = json!({"rustVersion":"0.5.3","networkImage":"mixr-net.exe"});
        assert!(NetworkImage::resolve(Some(Current), Some(&rebound)).is_err());
        assert!(
            NetworkImage::resolve(None, Some(&json!({"networkImage":r"..\other.exe"}))).is_err()
        );
        Ok(())
    }
    #[test]
    fn same_service_name_is_not_ownership() {
        let dir = Path::new(BIN);
        for cmd in [
            r#""D:\Other\mixr-net.exe" service"#,
            r#""C:\Program Files\MIXR Network\other.exe" service"#,
            r#""C:\Program Files\MIXR Network\..\other\mixr-net.exe" service"#,
            r#""C:\Program Files\MIXR Network\mixr-net.exe" SERVICE"#,
            r#""C:\Program Files\MIXR Network\mixr-net.exe" service --extra"#,
            r#"C:\Program Files\MIXR Network\mixr-net.exe service"#,
            r#""C:\Program Files\MIXR Network\mixr-net.exe""#,
        ] {
            assert!(NetworkImage::identify(dir, &fixture(cmd)).is_err(), "{cmd}");
        }
        let mut cfg = fixture(SERVER_2025);
        cfg.account_name = Some("OtherAccount".into());
        assert!(NetworkImage::identify(dir, &cfg).is_err());
        cfg = fixture(SERVER_2025);
        cfg.service_type = ServiceType::SHARE_PROCESS;
        assert!(NetworkImage::identify(dir, &cfg).is_err());
        cfg = fixture(SERVER_2025);
        cfg.start_type = ServiceStartType::OnDemand;
        assert!(NetworkImage::identify(dir, &cfg).is_err());
    }
    #[test]
    fn replacement_and_rollback_follow_the_registered_file_only() -> Result<()> {
        use crate::transaction::Transaction;
        use std::fs;
        for registered in NetworkImage::ALL {
            let tmp = crate::test_dir()?;
            let dir = tmp.path().join("MIXR Network");
            fs::create_dir(&dir)?;
            let path = registered.path(&dir);
            let cmd = format!("\"{}\" service", path.display());
            let image = NetworkImage::identify(&dir, &fixture(&cmd))?;
            let other = NetworkImage::ALL
                .into_iter()
                .find(|v| *v != image)
                .unwrap()
                .path(&dir);
            fs::write(&path, b"old")?;
            fs::write(&other, b"unrelated")?;
            let mut tx = Transaction::new();
            tx.replace(&image.path(&dir), b"new Rust service")?;
            assert_eq!(fs::read(&path)?, b"new Rust service");
            assert_eq!(fs::read(&other)?, b"unrelated");
            tx.rollback()?;
            assert_eq!(fs::read(&path)?, b"old");
            assert_eq!(fs::read(&other)?, b"unrelated");
        }
        Ok(())
    }
}
