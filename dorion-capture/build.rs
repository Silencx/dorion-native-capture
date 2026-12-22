//! Makes Windows load the exe's DLLs only from System32, also those it loads before main().
//!
//! Puts icon.ico in the exe, as resource 1. Writes the resource file itself, so building needs no
//! resource compiler; the linker accepts it as it is.

const ICON: u16 = 3;
const ICON_GROUP: u16 = 14;

fn resource(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes()); // size of this header
    for v in [0xffff, kind, 0xffff, id] {
        out.extend(v.to_le_bytes());
    }
    out.extend([0; 16]); // versions, flags, language: none
    out.extend(data);
    out.resize(out.len().next_multiple_of(4), 0);
}

fn main() {
    println!("cargo::rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=icon.ico");
    let ico = std::fs::read("icon.ico").expect("icon.ico");
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    let mut out = Vec::new();
    resource(&mut out, 0, 0, &[]); // every resource file starts with an empty one
    let mut group = ico[..6].to_vec();
    for i in 0..count {
        // 16 bytes per picture; the last eight are its size and place in the file.
        let entry = &ico[6 + 16 * i as usize..][..16];
        let number = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap()) as usize;
        resource(&mut out, ICON, i + 1, &ico[number(12)..][..number(8)]);
        group.extend(&entry[..12]);
        group.extend((i + 1).to_le_bytes());
    }
    resource(&mut out, ICON_GROUP, 1, &group);
    let path = std::path::Path::new(&std::env::var_os("OUT_DIR").unwrap()).join("icon.res");
    std::fs::write(&path, out).expect("icon.res");
    println!("cargo::rustc-link-arg-bins={}", path.display());
}
