use super::{
    CURRENT, Event, Job, Outcome, RELEASES, Result,
    release::{self, MAX_SUMS, Package, SUMS},
};
use http_body_util::{BodyExt, Empty};
use hyper::{Request, Response, StatusCode, Uri, body::Incoming, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use sha2::{Digest, Sha256};
use std::{
    env::consts::{ARCH, OS},
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::{net::TcpStream, sync::oneshot, time::timeout};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs, pki_types::ServerName},
};

const API: &str = "https://api.github.com/repos/xjfyt/TwinDesk/releases";
const PAGE_SIZE: usize = 30;
const MAX_PAGES: usize = 4;
const MAX_LIST: u64 = 4 * 1024 * 1024;
const NETWORK: &str = "无法连接 GitHub，请检查网络后重试";
const TIMEOUT: &str = "请求超时，请检查网络后重试";
const DISK: &str = "无法写入下载目录，请检查权限和磁盘空间";
const EXISTS: &str = "下载目录已有同名文件，请先移走该文件再重试";
pub(super) const CANCELLED: &str = "已取消";

fn connector() -> Result<TlsConnector> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        return Err("无法读取系统根证书");
    }
    let config = ClientConfig::builder_with_provider(aws_lc_rs::default_provider().into())
        .with_safe_default_protocol_versions()
        .map_err(|_| "无法初始化 TLS")?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(std::sync::Arc::new(config)))
}

// GitHub issues a signed, short-lived asset URL. Match the entire authority,
// including any userinfo or explicit port, before DNS or a second request.
fn asset_redirect(uri: &Uri) -> bool {
    uri.scheme_str() == Some("https")
        && matches!(
            uri.authority().map(|a| a.as_str()),
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
        )
}

async fn request(tls: &TlsConnector, uri: &Uri) -> Result<Response<Incoming>> {
    let host = uri.host().ok_or(NETWORK)?;
    let name = ServerName::try_from(host.to_owned()).map_err(|_| NETWORK)?;
    let tcp = TcpStream::connect((host, 443)).await.map_err(|_| NETWORK)?;
    let stream = tls
        .connect(name, tcp)
        .await
        .map_err(|_| "GitHub 安全连接失败，请检查系统时间和证书")?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| NETWORK)?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let get = Request::get(uri.path_and_query().ok_or(NETWORK)?.as_str())
        .header(header::HOST, host)
        .header(header::USER_AGENT, "TwinDesk")
        .header(header::CONNECTION, "close")
        .body(Empty::<hyper::body::Bytes>::new())
        .map_err(|_| NETWORK)?;
    sender.send_request(get).await.map_err(|_| NETWORK)
}

async fn fetch(
    tls: &TlsConnector,
    url: &str,
    limit: u64,
    mut consume: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let uri = url.parse().map_err(|_| NETWORK)?;
    let wait = Duration::from_secs(20);
    let mut response = timeout(wait, request(tls, &uri))
        .await
        .map_err(|_| TIMEOUT)??;
    if response.status().is_redirection() && uri.host() == Some("github.com") {
        let redirect = response
            .headers()
            .get(header::LOCATION)
            .and_then(|value| Uri::try_from(value.as_bytes()).ok())
            .filter(asset_redirect)
            .ok_or("安装包下载地址不受信任")?;
        response = timeout(wait, request(tls, &redirect))
            .await
            .map_err(|_| TIMEOUT)??;
    }
    match response.status() {
        StatusCode::OK => {}
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
            return Err("GitHub 限制了访问，请稍后重试");
        }
        StatusCode::NOT_FOUND => return Err("发布文件已失效，请重新检查更新"),
        _ => return Err("GitHub 返回异常状态，请稍后重试"),
    }
    let mut body = response.into_body();
    let mut remaining = limit;
    while let Some(frame) = timeout(wait, body.frame()).await.map_err(|_| TIMEOUT)? {
        if let Ok(bytes) = frame.map_err(|_| "下载中断，请重试")?.into_data() {
            remaining = remaining
                .checked_sub(bytes.len() as u64)
                .ok_or("响应超出大小限制")?;
            consume(&bytes)?;
        }
    }
    Ok(())
}

async fn metadata(tls: &TlsConnector, url: &str, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fetch(tls, url, limit, |data| {
        bytes.extend_from_slice(data);
        Ok(())
    })
    .await?;
    Ok(bytes)
}

struct Pending {
    file: tempfile::NamedTempFile,
    hash: Sha256,
    received: u64,
}

impl Pending {
    fn new(dir: &Path) -> Result<Self> {
        let file = tempfile::Builder::new()
            .prefix(".TwinDesk-")
            .suffix(".part")
            .tempfile_in(dir)
            .map_err(|_| DISK)?;
        Ok(Self {
            file,
            hash: Sha256::new(),
            received: 0,
        })
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.file.write_all(bytes).map_err(|_| DISK)?;
        self.hash.update(bytes);
        self.received += bytes.len() as u64;
        Ok(())
    }

    fn finish(self, path: PathBuf, size: u64, expected: &str) -> Result<PathBuf> {
        if self.received != size || format!("{:x}", self.hash.finalize()) != expected {
            return Err("安装包大小或 SHA-256 不符，已丢弃下载文件");
        }
        self.file.as_file().sync_all().map_err(|_| DISK)?;
        self.file.persist_noclobber(&path).map_err(|e| {
            if e.error.kind() == ErrorKind::AlreadyExists {
                EXISTS
            } else {
                DISK
            }
        })?;
        Ok(path)
    }
}

async fn download(
    tls: &TlsConnector,
    package: &Package,
    events: &flume::Sender<Event>,
) -> Result<(PathBuf, String)> {
    let dir = dirs::download_dir()
        .filter(|p| p.is_absolute())
        .ok_or(DISK)?
        .join("TwinDesk");
    fs::create_dir_all(&dir).map_err(|_| DISK)?;
    let path = dir.join(&package.name);
    let base = format!("{RELEASES}/download/v{}", package.version);
    let sums = metadata(tls, &format!("{base}/{SUMS}"), MAX_SUMS).await?;
    let expected = package.checksum(&sums)?;
    if path.try_exists().map_err(|_| DISK)? {
        let mut file = fs::File::open(&path).map_err(|_| EXISTS)?;
        verify(&mut file, package.size, &expected).map_err(|_| EXISTS)?;
        return Ok((path, expected));
    }
    let mut pending = Pending::new(&dir)?;
    let mut last = Instant::now();
    fetch(
        tls,
        &format!("{base}/{}", package.name),
        package.size,
        |chunk| {
            pending.write(chunk)?;
            if last.elapsed() >= Duration::from_millis(150) && events.is_empty() {
                let _ = events.try_send(Event::Progress(pending.received));
                last = Instant::now();
            }
            Ok(())
        },
    )
    .await?;
    // Let a pending cancellation win before publishing a verified file.
    tokio::task::yield_now().await;
    Ok((pending.finish(path, package.size, &expected)?, expected))
}

pub(super) fn verify(file: &mut fs::File, size: u64, expected: &str) -> Result<()> {
    let fail = "安装包已改变，请重新下载";
    let meta = file.metadata().map_err(|_| fail)?;
    if !meta.is_file() || meta.len() != size {
        return Err(fail);
    }
    let mut sha = Sha256::new();
    if std::io::copy(file, &mut sha).map_err(|_| fail)? != size
        || format!("{:x}", sha.finalize()) != expected
    {
        return Err(fail);
    }
    Ok(())
}

async fn check(
    local: &str,
    suffix: &str,
    mut page: impl AsyncFnMut(usize, u64) -> Result<Vec<u8>>,
) -> Result<release::Catalog> {
    let mut search = release::Search::new(local, suffix)?;
    let mut remaining = MAX_LIST;
    for number in 1..=MAX_PAGES {
        let bytes = page(number, remaining).await?;
        remaining = remaining
            .checked_sub(bytes.len() as u64)
            .ok_or("响应超出大小限制")?;
        if search.page(&bytes)? < PAGE_SIZE || search.complete() || remaining == 0 {
            break;
        }
    }
    search.finish()
}

async fn execute(job: Job, events: &flume::Sender<Event>) -> Result<Outcome> {
    let tls = connector()?;
    match job {
        Job::Check { .. } => {
            let suffix = release::target(OS, ARCH).ok_or("暂不支持本机平台")?;
            check(CURRENT, suffix, async |number, remaining| {
                let url = format!("{API}?per_page={PAGE_SIZE}&page={number}");
                metadata(&tls, &url, remaining).await
            })
            .await
            .map(Outcome::Checked)
        }
        Job::Download(package) => download(&tls, &package, events)
            .await
            .map(Outcome::Downloaded),
    }
}

pub(super) fn run(
    job: Job,
    stop: oneshot::Receiver<()>,
    events: &flume::Sender<Event>,
) -> Result<Outcome> {
    let seconds = match job {
        Job::Check { .. } => 30,
        Job::Download(_) => 600,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "无法启动更新任务")?;
    let result = runtime.block_on(async {
        tokio::select! {
            biased;
            _ = stop => Err(CANCELLED),
            result = timeout(Duration::from_secs(seconds), execute(job, events)) => result.map_err(|_| TIMEOUT)?,
        }
    });
    // A blocked system DNS lookup must not delay cancellation or app shutdown.
    runtime.shutdown_background();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn mobile_pages_cannot_hide_desktop_update_and_rollback() {
        use serde_json::json;
        let mobile = json!({
            "tag_name": "mobile-v3.3.5-build.42",
            "draft": false, "prerelease": true, "assets": []
        });
        let mut budget = MAX_LIST;
        let mut pages = 0;
        let catalog = check("0.1.0-beta.6", "x64.exe", async |number, remaining| {
            pages += 1;
            assert_eq!((number, remaining), (pages, budget));
            let mut rows = vec![mobile.clone(); PAGE_SIZE];
            if matches!(number, 2..=4) {
                let version = match number {
                    2 => "0.1.0-beta.10",
                    3 => "0.1.0-beta.5",
                    _ => "0.1.0",
                };
                rows[0] = json!({
                    "tag_name": format!("v{version}"), "draft": false, "prerelease": number != 4,
                    "assets": [
                        {"name": SUMS, "size": 64},
                        {"name": format!("TwinDesk-{version}-x64.exe"), "size": 128}
                    ]
                });
            }
            let bytes = serde_json::to_vec(&rows).unwrap();
            budget -= bytes.len() as u64;
            Ok(bytes)
        })
        .await
        .unwrap();
        assert_eq!(pages, 4);
        assert_eq!(catalog.update.unwrap().version.to_string(), "0.1.0");
        assert_eq!(
            catalog.previous.unwrap().version.to_string(),
            "0.1.0-beta.5"
        );

        let mut pages = 0;
        let full = serde_json::to_vec(&vec![mobile; PAGE_SIZE]).unwrap();
        let result = check("0.1.0-beta.6", "x64.exe", async |_, _| {
            pages += 1;
            Ok(full.clone())
        })
        .await;
        assert!(result.is_err());
        assert_eq!(pages, MAX_PAGES);
    }

    #[test]
    fn redirects_reject_downgrade_credentials_ports_and_lookalikes() {
        let trusted = |text: &str| asset_redirect(&text.parse().unwrap());
        assert!(trusted(
            "https://release-assets.githubusercontent.com/id?token=1"
        ));
        for bad in [
            "http://release-assets.githubusercontent.com/a",
            "https://objects.githubusercontent.com.attacker.example/a",
            "https://objects.githubusercontent.com@attacker.example/a",
            "https://other@objects.githubusercontent.com/a",
            "https://objects.githubusercontent.com:8443/a",
            "/relative",
        ] {
            assert!(!trusted(bad));
        }
    }

    #[test]
    fn cancelled_job_stops_before_network_access() {
        let (stop, cancelled) = oneshot::channel();
        stop.send(()).unwrap();
        let (events, _) = flume::bounded(2);
        let result = run(Job::Check { automatic: true }, cancelled, &events);
        assert!(matches!(result, Err(CANCELLED)));
    }

    #[test]
    fn publish_only_complete_verified_files_and_never_overwrite() {
        const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("package.zip");
        let start = || {
            let mut file = Pending::new(dir.path()).unwrap();
            file.write(b"a").unwrap();
            file.write(b"bc").unwrap();
            file
        };
        drop(start());
        assert!(start().finish(path.clone(), 4, ABC).is_err());
        assert!(start().finish(path.clone(), 3, &"0".repeat(64)).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        start().finish(path.clone(), 3, ABC).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"abc");
        fs::write(&path, b"user file").unwrap();
        assert_eq!(start().finish(path.clone(), 3, ABC), Err(EXISTS));
        assert_eq!(fs::read(path).unwrap(), b"user file");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
