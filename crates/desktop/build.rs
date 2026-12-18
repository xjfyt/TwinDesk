// TwinDesk — Copyright (C) 2026 inukaasith. GPL-3.0, see LICENSE.
// Embeds the light TwinDesk application icon as resource ID 1 (what GPUI's
// Windows backend loads for the window/taskbar icon) and version metadata.

fn main() {
    println!("cargo:rerun-if-changed=assets/TwinDesk.ico");
    println!("cargo:rerun-if-env-changed=TWINDESK_BUILD_VERSION");
    println!("cargo:rerun-if-env-changed=RC_PATH");

    #[cfg(windows)]
    embed_windows_resources();
}

#[cfg(windows)]
fn embed_windows_resources() {
    let manifest_dir = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"),
    );
    let icon = manifest_dir.join("assets").join("TwinDesk.ico");
    let icon = icon
        .to_str()
        .expect("TwinDesk.ico path must be valid UTF-8")
        // winresource escapes backslashes in the generated .rc; forward
        // slashes keep the absolute path intact for rc.exe.
        .replace('\\', "/");

    let version = std::env::var("TWINDESK_BUILD_VERSION")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| std::env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION"));
    let numeric = numeric_version(&version);

    let mut resource = winresource::WindowsResource::new();
    if let Some(toolkit) = toolkit_path() {
        resource.set_toolkit_path(&toolkit.to_string_lossy());
    }
    resource
        .set_icon(&icon)
        .set("ProductName", "TwinDesk")
        .set("FileDescription", "TwinDesk")
        .set("OriginalFilename", "TwinDesk.exe")
        .set("LegalCopyright", "TwinDesk (GPL-3.0)")
        .set("ProductVersion", &version)
        .set("FileVersion", &version)
        .set_version_info(winresource::VersionInfo::FILEVERSION, numeric)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, numeric);
    resource
        .compile()
        .expect("failed to embed Windows resources");
}

/// Locate the directory holding `rc.exe` inside the installed Windows SDK.
/// winresource otherwise queries the registry with `reg.exe`, which fails in
/// restricted shells. Returns `None` to let winresource fall back to its own
/// lookup.
#[cfg(windows)]
fn toolkit_path() -> Option<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("RC_PATH") {
        let path = std::path::PathBuf::from(path);
        if path.is_file() {
            return path.parent().map(std::path::Path::to_path_buf);
        }
    }
    // Build scripts run on the host, so pick an rc.exe that can execute here.
    let host = std::env::var("HOST").unwrap_or_default();
    let arches: &[&str] = if host.starts_with("aarch64") {
        &["arm64", "x64", "x86"]
    } else if host.starts_with("x86_64") {
        &["x64", "x86"]
    } else {
        &["x86", "x64"]
    };
    let mut roots = Vec::new();
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        let Some(base) = std::env::var_os(var) else {
            continue;
        };
        let bin = std::path::PathBuf::from(base)
            .join("Windows Kits")
            .join("10")
            .join("bin");
        if let Ok(entries) = std::fs::read_dir(&bin) {
            let mut versions: Vec<_> = entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| path.is_dir())
                .collect();
            versions.sort();
            versions.reverse();
            roots.extend(versions);
        }
        roots.push(bin);
    }
    roots.into_iter().find_map(|root| {
        arches
            .iter()
            .map(|arch| root.join(arch))
            .find(|dir| dir.join("rc.exe").is_file())
    })
}

/// Reserve the highest revision for the stable installer of each series.
#[cfg(windows)]
fn numeric_version(version: &str) -> u64 {
    let mut parts = [0u16; 4];
    if version.split('.').count() == 3 && !version.contains(['-', '+']) {
        parts[3] = u16::MAX;
    }
    let version = version.replace("-beta.", ".");
    let core = version.split(['-', '+']).next().unwrap_or(&version);
    for (slot, text) in parts.iter_mut().zip(core.split('.')) {
        *slot = text.parse().unwrap_or(0);
    }
    (u64::from(parts[0]) << 48)
        | (u64::from(parts[1]) << 32)
        | (u64::from(parts[2]) << 16)
        | u64::from(parts[3])
}
