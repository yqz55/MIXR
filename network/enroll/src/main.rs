mod plan;
mod registry;
mod service;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail};
use registry::{Result as DbResult, transaction};
use std::{env, path::PathBuf};

fn main() -> Result<()> {
    let dir = env::var_os("MIXR_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/mixr-enroll"));
    let args: Vec<_> = env::args().skip(1).collect();
    let strings: Vec<_> = args.iter().map(String::as_str).collect();
    match strings.as_slice() {
        ["serve"] => {
            let creds = PathBuf::from(
                env::var_os("CREDENTIALS_DIRECTORY").context("missing service credentials")?,
            );
            service::serve(dir, creds)?;
        }
        ["list"] => transaction(&dir, false, false, |r, _| -> DbResult<()> {
            for s in r.0.values().filter(|s| !s.address.is_empty()) {
                if s.fingerprint.is_empty() {
                    println!("{} reserved until {}", s.address, s.deadline);
                } else {
                    println!("{} registered {:?} {}", s.address, s.name, s.fingerprint);
                }
            }
            Ok(())
        })?,
        ["plan-status"] => println!(
            "{}",
            transaction(&dir, false, false, |r, at| Ok(r.view(at)))?
        ),
        ["operator", id] => transaction(&dir, true, true, |r, _| r.set_operator(id))?,
        ["revoke", ip] => transaction(&dir, true, true, |r, _| r.revoke(ip))?,
        ["issue-package", days] | ["issue", _, days] => {
            let address = if strings[0] == "issue" {
                Some(strings[1])
            } else {
                None
            };
            let days = days.parse()?;
            let (ticket, deadline) =
                transaction(&dir, true, false, |r, at| r.issue(address, days, at))?;
            println!("{ticket}");
            if address.is_none() && env::var("MIXR_ISSUE_RECEIPT").as_deref() == Ok("1") {
                println!("{deadline}");
            }
        }
        _ => bail!(
            "mixr-enroll serve | issue ADDRESS DAYS | issue-package DAYS | revoke ADDRESS | operator FINGERPRINT | plan-status | list"
        ),
    }
    Ok(())
}
