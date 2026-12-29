//! Write the Win32 resources directly so the build needs no resource script.
use std::{env, fs, path::PathBuf};
fn word(v: &mut Vec<u8>, x: u16) {
    v.extend(x.to_le_bytes())
}
fn dword(v: &mut Vec<u8>, x: u32) {
    v.extend(x.to_le_bytes())
}
fn utf16(v: &mut Vec<u8>, s: &str) {
    for u in s.encode_utf16().chain([0]) {
        word(v, u)
    }
}
fn align(v: &mut Vec<u8>) {
    while v.len() % 4 != 0 {
        v.push(0)
    }
}
fn item(out: &mut Vec<u8>, ty: u16, id: u16, bytes: &[u8]) {
    align(out);
    dword(out, bytes.len() as u32);
    dword(out, 32);
    for n in [0xffff, ty, 0xffff, id] {
        word(out, n)
    }
    dword(out, 0);
    word(out, if ty == 0 { 0 } else { 0x1030 });
    word(out, 0);
    dword(out, 0);
    dword(out, 0);
    out.extend(bytes);
    align(out)
}
fn block(key: &str, text: bool, data: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut v = vec![];
    word(&mut v, 0);
    word(
        &mut v,
        (if text { data.len() / 2 } else { data.len() }) as u16,
    );
    word(&mut v, text as u16);
    utf16(&mut v, key);
    align(&mut v);
    v.extend(data);
    for c in children {
        align(&mut v);
        v.extend(c)
    }
    let n = u16::try_from(v.len()).unwrap();
    v[..2].copy_from_slice(&n.to_le_bytes());
    v
}
fn version(name: &str, description: &str) -> Vec<u8> {
    let v = env!("CARGO_PKG_VERSION");
    let mut fields = [0u16; 4];
    for (f, x) in fields.iter_mut().zip(v.split('.')) {
        *f = x.parse().expect("numeric version")
    }
    let hi = (u32::from(fields[0]) << 16) | u32::from(fields[1]);
    let lo = (u32::from(fields[2]) << 16) | u32::from(fields[3]);
    let mut fixed = vec![];
    for n in [
        0xfeef04bd, 0x10000, hi, lo, hi, lo, 0x3f, 0, 0x40004, 1, 0, 0, 0,
    ] {
        dword(&mut fixed, n)
    }
    let strings = [
        ("FileDescription", description),
        ("FileVersion", v),
        ("InternalName", name),
        ("OriginalFilename", name),
        ("ProductName", "MIXR"),
        ("ProductVersion", v),
    ];
    let entries = strings.map(|(key, s)| {
        let mut data = vec![];
        utf16(&mut data, s);
        block(key, true, &data, &[])
    });
    let table = block("040904B0", true, &[], &entries);
    let text = block("StringFileInfo", true, &[], &[table]);
    let lang = block("Translation", false, &[9, 4, 176, 4], &[]);
    block(
        "VS_VERSION_INFO",
        false,
        &fixed,
        &[text, block("VarFileInfo", true, &[], &[lang])],
    )
}
pub fn embed(name: &str, description: &str) {
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    println!("cargo:rerun-if-changed=../../assets/MIXR.ico");
    println!("cargo:rerun-if-changed=../../build-support/resources.rs");
    let ico = include_bytes!("../assets/MIXR.ico");
    assert_eq!(&ico[..4], &[0, 0, 1, 0]);
    let mut out = vec![];
    item(&mut out, 0, 0, &[]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut group = ico[..6].to_vec();
    for (i, row) in ico[6..6 + 16 * count].chunks_exact(16).enumerate() {
        let id = (i + 1) as u16;
        let n = u32::from_le_bytes(row[8..12].try_into().unwrap()) as usize;
        let pos = u32::from_le_bytes(row[12..].try_into().unwrap()) as usize;
        item(&mut out, 3, id, &ico[pos..pos + n]);
        group.extend(&row[..12]);
        word(&mut group, id)
    }
    item(&mut out, 14, 1, &group);
    item(&mut out, 16, 1, &version(name, description));
    let path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("brand.res");
    fs::write(&path, out).unwrap();
    println!("cargo:rustc-link-arg={}", path.display())
}
