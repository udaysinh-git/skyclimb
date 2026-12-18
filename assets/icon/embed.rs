// Shared by the build scripts that put the app icon into an executable (`include!`d). It turns
// `skyclimb.ico` into a compiled resource file (.res) and hands it to the MSVC linker, which
// takes .res files as input. No resource compiler, no build dependency.

/// Writes `OUT_DIR/skyclimb-icon.res` from the icon at `ico` and links it into the crate's
/// binaries. Does nothing off MSVC or when the icon cannot be read.
fn embed_icon(ico: &std::path::Path) {
    println!("cargo:rerun-if-changed={}", ico.display());
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let Ok(data) = std::fs::read(ico) else {
        println!("cargo:warning=app icon not found at {}", ico.display());
        return;
    };
    let Some(res) = icon_res(&data) else {
        println!("cargo:warning=app icon at {} is not an .ico file", ico.display());
        return;
    };
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("skyclimb-icon.res");
    std::fs::write(&out, res).expect("write the icon resource");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

/// The .res bytes: an empty header entry, one RT_ICON per image (ids 1..n) and RT_GROUP_ICON 1.
fn icon_res(ico: &[u8]) -> Option<Vec<u8>> {
    let u16_at = |i: usize| -> Option<u16> { Some(u16::from_le_bytes(ico.get(i..i + 2)?.try_into().ok()?)) };
    let u32_at = |i: usize| -> Option<u32> { Some(u32::from_le_bytes(ico.get(i..i + 4)?.try_into().ok()?)) };
    if u16_at(0)? != 0 || u16_at(2)? != 1 {
        return None;
    }
    let count = u16_at(4)? as usize;
    if count == 0 || count > 64 {
        return None;
    }
    let mut res = Vec::new();
    let entry = |res: &mut Vec<u8>, kind: u16, id: u16, flags: u16, body: &[u8]| {
        res.extend_from_slice(&(body.len() as u32).to_le_bytes());
        res.extend_from_slice(&32u32.to_le_bytes());
        res.extend_from_slice(&[0xFF, 0xFF]);
        res.extend_from_slice(&kind.to_le_bytes());
        res.extend_from_slice(&[0xFF, 0xFF]);
        res.extend_from_slice(&id.to_le_bytes());
        res.extend_from_slice(&0u32.to_le_bytes()); // data version
        res.extend_from_slice(&flags.to_le_bytes());
        res.extend_from_slice(&(if kind == 0 { 0u16 } else { 0x0409 }).to_le_bytes());
        res.extend_from_slice(&0u32.to_le_bytes()); // version
        res.extend_from_slice(&0u32.to_le_bytes()); // characteristics
        res.extend_from_slice(body);
        while !res.len().is_multiple_of(4) {
            res.push(0);
        }
    };
    entry(&mut res, 0, 0, 0, &[]);
    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(count as u16).to_le_bytes());
    for n in 0..count {
        let e = 6 + n * 16;
        let head = ico.get(e..e + 12)?;
        let size = u32_at(e + 8)? as usize;
        let at = u32_at(e + 12)? as usize;
        let image = ico.get(at..at.checked_add(size)?)?;
        let id = (n + 1) as u16;
        entry(&mut res, 3, id, 0x1010, image);
        group.extend_from_slice(head);
        group.extend_from_slice(&id.to_le_bytes());
    }
    entry(&mut res, 14, 1, 0x1030, &group);
    Some(res)
}
