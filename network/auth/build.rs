//! Select the same deployment for the Windows client and the Linux services.
use std::{collections::BTreeMap, fs, io::ErrorKind, net::SocketAddrV4};

fn main() {
    // Watch the directory so creating or deleting local.conf also triggers a rebuild.
    println!("cargo::rerun-if-changed=deployment");
    let config = match fs::read_to_string("deployment/local.conf") {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            fs::read_to_string("deployment/example.conf").expect("missing deployment/example.conf")
        }
        Err(e) => panic!("cannot read deployment/local.conf: {e}"),
    };

    let mut fields = BTreeMap::new();
    for line in config.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let (name, value) = line
            .split_once('=')
            .expect("expected NAME=value in deployment config");
        assert!(
            fields.insert(name, value).is_none(),
            "duplicate deployment setting"
        );
    }
    for key in ["AUTHORITY", "RELAY", "LEGACY_RELAY"] {
        let address = fields
            .remove(key)
            .unwrap_or_else(|| panic!("missing {key}"))
            .parse::<SocketAddrV4>()
            .unwrap_or_else(|_| panic!("{key} must be IPv4:port"));
        assert_ne!(address.port(), 0, "invalid port for {key}");
        println!("cargo::rustc-env=MIXR_{key}={address}");
    }
    let pin = fields.remove("PIN").expect("missing PIN");
    assert!(fields.is_empty(), "unknown deployment setting");
    assert!(
        pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected a SHA-256 certificate fingerprint in PIN"
    );
    println!("cargo::rustc-env=MIXR_PIN={}", pin.to_ascii_uppercase());
}
