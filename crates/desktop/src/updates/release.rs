use super::Result;
use serde::Deserialize;
use std::fmt;

pub(super) const SUMS: &str = "SHA256SUMS.txt";
pub(super) const MAX_SUMS: u64 = 64 * 1024;
const MAX_PACKAGE: u64 = 512 * 1024 * 1024;

pub(super) fn target(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Some("macOS-arm64.zip"),
        ("macos", "x86_64") => Some("macOS-x64.zip"),
        ("windows", "aarch64") => Some("arm64.exe"),
        ("windows", "x86_64") => Some("x64.exe"),
        ("linux", "aarch64") => Some("Linux-arm64.tar.gz"),
        ("linux", "x86_64") => Some("Linux-x64.tar.gz"),
        _ => None,
    }
}

// Compare the three numeric components first, then rank a stable release
// above every beta of the same version, including u32::MAX.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Channel {
    Beta(u32),
    Stable,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) struct Version([u32; 3], Channel);

impl Version {
    const FIRST: Self = Self([0, 1, 0], Channel::Beta(1));
    #[cfg(windows)]
    pub(super) const SERVICE_PAUSE: Self = Self([0, 1, 0], Channel::Beta(6));

    // Only the canonical format produced by Desktop build may enter a URL or path.
    pub(super) fn parse(version: &str) -> Option<Self> {
        let (base, channel) = match version.split_once("-beta.") {
            Some((base, number)) => {
                let number = number.parse().ok()?;
                if number == 0 {
                    return None;
                }
                (base, Channel::Beta(number))
            }
            None => (version, Channel::Stable),
        };
        let mut parts = base.split('.');
        let parsed = Self(
            [
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
            ],
            channel,
        );
        (parsed.to_string() == version).then_some(parsed)
    }

    pub(super) fn stable(self) -> bool {
        self.1 == Channel::Stable
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")?;
        if let Channel::Beta(number) = self.1 {
            write!(f, "-beta.{number}")?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Clone)]
pub(super) struct Package {
    pub version: Version,
    pub name: String,
    pub size: u64,
    digest: Option<String>,
}

impl Release {
    fn asset(&self, name: &str, max: u64) -> Option<&Asset> {
        let mut matches = self.assets.iter().filter(|a| a.name == name);
        let asset = matches.next()?;
        ((1..=max).contains(&asset.size) && matches.next().is_none()).then_some(asset)
    }

    fn package(&self, version: Version, suffix: &str) -> Option<Package> {
        self.asset(SUMS, MAX_SUMS)?;
        let name = format!("TwinDesk-{version}-{suffix}");
        let (name, asset) = if let Some(asset) = self.asset(&name, MAX_PACKAGE) {
            (name, asset)
        } else if version == Version::FIRST {
            let old = format!("TwinDesk-Rust-{version}-{suffix}");
            let asset = self.asset(&old, MAX_PACKAGE)?;
            (old, asset)
        } else {
            return None;
        };
        Some(Package {
            version,
            name,
            size: asset.size,
            digest: asset.digest.clone(),
        })
    }
}

pub(super) struct Catalog {
    pub latest: Version,
    pub newer: bool,
    pub update: Option<Package>,
    pub previous: Option<Package>,
}

// Keep just the two relevant packages across pages. A release without
// its exact package still counts as latest, never silently downgrade it.
pub(super) struct Search<'a> {
    local: Version,
    suffix: &'a str,
    latest: Option<Version>,
    update: Option<Package>,
    previous: Option<Package>,
}

impl<'a> Search<'a> {
    pub fn new(local: &str, suffix: &'a str) -> Result<Self> {
        Ok(Self {
            local: Version::parse(local).ok_or("无法识别本机版本，请查看发布记录")?,
            suffix,
            latest: None,
            update: None,
            previous: None,
        })
    }

    pub fn page(&mut self, json: &[u8]) -> Result<usize> {
        let releases: Vec<Release> =
            serde_json::from_slice(json).map_err(|_| "GitHub 发布信息格式有误")?;
        let count = releases.len();
        for release in releases {
            if release.draft {
                continue;
            }
            let Some(version) = release.tag_name.strip_prefix('v').and_then(Version::parse) else {
                continue;
            };
            if version.stable() == release.prerelease {
                continue;
            }
            if (version.stable() || !self.local.stable())
                && self.latest.is_none_or(|latest| version > latest)
            {
                self.latest = Some(version);
                if version > self.local {
                    self.update = release.package(version, self.suffix);
                }
            }
            // Rollback is user-initiated. Prefer a previous stable build for
            // stable clients, but allow the first stable release to roll back.
            let rank = |v: Version| (self.local.stable() && v.stable(), v);
            if version < self.local
                && self
                    .previous
                    .as_ref()
                    .is_none_or(|p| rank(version) > rank(p.version))
                && let Some(package) = release.package(version, self.suffix)
            {
                self.previous = Some(package);
            }
        }
        Ok(count)
    }

    pub fn complete(&self) -> bool {
        // A newer beta may be listed before the stable release of the same
        // core. Keep scanning within the page budget for that promotion and
        // for an eligible stable rollback.
        self.latest.is_some_and(|v| v >= self.local && v.stable())
            && (self.local == Version::FIRST
                || self
                    .previous
                    .as_ref()
                    .is_some_and(|p| !self.local.stable() || p.version.stable()))
    }

    pub fn finish(self) -> Result<Catalog> {
        let latest = self.latest.ok_or("近期没有找到适用的桌面版本")?;
        Ok(Catalog {
            latest,
            newer: latest > self.local,
            update: self.update,
            previous: self.previous,
        })
    }
}

impl Package {
    pub(super) fn checksum(&self, sums: &[u8]) -> Result<String> {
        let mut found = None;
        for line in std::str::from_utf8(sums)
            .map_err(|_| "校验清单格式有误")?
            .lines()
        {
            let Some((hash, name)) = line.split_once("  ").or_else(|| line.split_once(" *")) else {
                continue;
            };
            if name != self.name {
                continue;
            }
            if found.is_some() || hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("校验清单中的 SHA-256 无效或重复");
            }
            found = Some(hash.to_ascii_lowercase());
        }
        let hash = found.ok_or("校验清单缺少对应的安装包")?;
        if let Some(digest) = &self.digest
            && !digest.eq_ignore_ascii_case(&format!("sha256:{hash}"))
        {
            return Err("GitHub 摘要与校验清单不一致，请重新检查更新");
        }
        Ok(hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn catalog(json: &[u8], local: &str, suffix: &str) -> Result<Catalog> {
        let mut search = Search::new(local, suffix)?;
        search.page(json)?;
        search.finish()
    }

    fn release(version: &str, name: &str) -> Value {
        json!({
            "tag_name": format!("v{version}"),
            "draft": false, "prerelease": true,
            "assets": [
                {"name": SUMS, "size": 144},
                {"name": name, "size": 8, "browser_download_url": "https://invalid.example/other"},
            ]
        })
    }

    #[test]
    fn beta_order_is_numeric_and_rollback_is_relative_to_local_build() {
        let old = "TwinDesk-Rust-0.1.0-beta.1-x64.exe";
        let new = "TwinDesk-0.1.0-beta.10-x64.exe";
        let mut draft = release("0.9.0-beta.5", new);
        draft["draft"] = json!(true);
        let mut stable = release("0.8.0-beta.1", new);
        stable["prerelease"] = json!(false);
        let bytes = serde_json::to_vec(&[
            draft,
            stable,
            release("0.1.0-beta.10", new),
            release("0.1.0-beta.1", old),
            release("0.1.0-beta.9", "TwinDesk-0.1.0-beta.9-x64.exe"),
            release("0.2.0-beta.3/../file", new),
            release("0.3.0-beta.01", new),
        ])
        .unwrap();
        let list = catalog(&bytes, "0.1.0-beta.2", "x64.exe").unwrap();
        assert_eq!(list.update.unwrap().name, new);
        assert_eq!(list.previous.unwrap().name, old);
        for version in ["0.1.0-beta.10", "0.2.0-beta.1"] {
            let list = catalog(&bytes, version, "x64.exe").unwrap();
            assert!(!list.newer && list.update.is_none());
        }
    }

    #[test]
    fn stable_promotes_beta_and_stays_off_the_preview_channel() {
        let desktop = |v: &str| {
            let mut entry = release(v, &format!("TwinDesk-{v}-x64.exe"));
            entry["prerelease"] = json!(v.contains("-beta."));
            entry
        };
        let bytes = serde_json::to_vec(&[
            desktop("0.1.0-beta.4294967295"),
            desktop("0.1.0"),
            release("0.2.0", "TwinDesk-0.2.0-x64.exe"), // metadata disagrees
            desktop("0.1.0-beta.6"),
        ])
        .unwrap();
        let beta = catalog(&bytes, "0.1.0-beta.7", "x64.exe").unwrap();
        assert_eq!(beta.update.unwrap().name, "TwinDesk-0.1.0-x64.exe");
        assert_eq!(beta.previous.unwrap().version.to_string(), "0.1.0-beta.6");
        let stable = catalog(&bytes, "0.1.0", "x64.exe").unwrap();
        assert!(!stable.newer && stable.update.is_none());
        assert_eq!(
            stable.previous.unwrap().version.to_string(),
            "0.1.0-beta.4294967295"
        );

        let bytes = serde_json::to_vec(&[
            desktop("0.3.0-beta.1"),
            desktop("0.2.2"),
            desktop("0.2.0-beta.7"),
            desktop("0.1.0"),
        ])
        .unwrap();
        let stable = catalog(&bytes, "0.2.0", "x64.exe").unwrap();
        assert_eq!(stable.update.unwrap().version.to_string(), "0.2.2");
        assert_eq!(stable.previous.unwrap().version.to_string(), "0.1.0");
    }

    #[test]
    fn malformed_tags_cannot_become_paths() {
        for bad in [
            "0.01.0",
            "0.1",
            "0.1.0.1",
            "0.1.0+local",
            "0.1.0-beta.0",
            "0.1.0-beta.01",
            "0.1.0/../../",
            "0.1.0-beta.4294967296",
            "0.1.0-rc.1",
        ] {
            assert!(Version::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_the_exact_target_and_bounded_assets_are_offered() {
        let version = "0.1.0-beta.2";
        for (os, arch, suffix) in [
            ("windows", "x86_64", "x64.exe"),
            ("windows", "aarch64", "arm64.exe"),
            ("macos", "aarch64", "macOS-arm64.zip"),
            ("macos", "x86_64", "macOS-x64.zip"),
            ("linux", "aarch64", "Linux-arm64.tar.gz"),
            ("linux", "x86_64", "Linux-x64.tar.gz"),
        ] {
            let name = format!("TwinDesk-{version}-{suffix}");
            let package = |r| {
                catalog(
                    &serde_json::to_vec(&[r]).unwrap(),
                    "0.1.0-beta.1",
                    target(os, arch).unwrap(),
                )
                .unwrap()
                .update
            };
            let mut valid = release(version, &name);
            assert_eq!(package(valid.clone()).unwrap().name, name);
            for wrong in [
                format!("../{name}"),
                format!("TwinDesk-Rust-{version}-{suffix}"),
                format!("{name}.bak"),
            ] {
                assert!(package(release(version, &wrong)).is_none());
            }
            valid["assets"][1]["size"] = json!(MAX_PACKAGE + 1);
            assert!(package(valid.clone()).is_none());
            valid["assets"][1]["size"] = json!(5);
            valid["assets"][0]["name"] = json!("checksum.txt");
            assert!(package(valid).is_none());
        }
        assert!(target("windows", "x86").is_none());
    }

    #[test]
    fn manifest_must_bind_one_digest_to_the_exact_file() {
        let hash = "ab".repeat(32);
        let package = Package {
            version: Version([0, 1, 0], Channel::Beta(2)),
            name: "package.exe".into(),
            size: 8,
            digest: Some(format!("sha256:{hash}")),
        };
        let line = format!("{}  package.exe\r\n", hash.to_uppercase());
        assert_eq!(package.checksum(line.as_bytes()).unwrap(), hash);
        for bad in [
            format!("{hash}  other-package.exe\n"),
            format!("{line}{line}"),
            "ab  package.exe\n".into(),
            format!("{}  package.exe\n", "cd".repeat(32)),
        ] {
            assert!(package.checksum(bad.as_bytes()).is_err());
        }
    }
}
