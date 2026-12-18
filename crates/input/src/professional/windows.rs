//! Local Windows Full KVM management. Only a user action may request a change.
use super::{Operation, Status};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    env, fs,
    os::windows::{
        ffi::OsStrExt,
        fs::MetadataExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf, Prefix},
    process::{Child, Command, Stdio},
    ptr::{addr_of_mut, null, null_mut},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_SERVICE_DOES_NOT_EXIST, GENERIC_ALL, GENERIC_WRITE, GetLastError, HLOCAL,
            LocalFree, MAX_PATH, WAIT_OBJECT_0,
        },
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER,
            Authorization::{ConvertStringSidToSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT},
            DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetTokenInformation, INHERIT_ONLY_ACE,
            IsValidAcl, IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSID, TOKEN_ELEVATION,
            TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser, WinBuiltinAdministratorsSid,
            WinLocalServiceSid, WinLocalSystemSid,
        },
        Storage::FileSystem::{
            DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD,
            FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA, WRITE_DAC, WRITE_OWNER,
        },
        System::{
            Pipes::PeekNamedPipe,
            Services::{
                CloseServiceHandle, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW,
                QueryServiceConfigW, QueryServiceStatus, SC_HANDLE, SC_MANAGER_CONNECT,
                SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
                SERVICE_WIN32_OWN_PROCESS,
            },
            SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
            Threading::{
                CREATE_NO_WINDOW, GetCurrentProcess, OpenProcessToken, WaitForSingleObject,
            },
        },
        UI::Shell::{CSIDL_COMMON_APPDATA, CSIDL_PROGRAM_FILES, SHGetFolderPathW},
    },
    core::{PCWSTR, w},
};

const TIMEOUT: &str = "Full KVM 操作超时，请稍后刷新确认状态";
const PROTECTED: &str = "请将完整的 TwinDesk 安装到受保护的 Program Files 目录";
const CONFLICT: &str = "检测到其他 Full KVM 安装或机器节点，请使用原安装程序管理";
const UNKNOWN: &str = "无法核实 Full KVM 服务归属，请稍后刷新";

/// Bound even synchronous filesystem and local SCM queries. Never queue a
/// second setup behind an outstanding approval or a stalled system call.
pub(super) fn run(op: Operation, stage: Option<PathBuf>) -> Status {
    let budget = match op {
        Operation::Refresh => 15,
        Operation::Enable | Operation::EnableSystem | Operation::Disable => 210,
    };
    let deadline = Instant::now() + Duration::from_secs(budget);
    let (tx, rx) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("fullkvm".into())
        .spawn(move || {
            let result = match GATE.try_lock() {
                Ok(_guard) => manage(op, stage.as_deref(), deadline),
                Err(_) => Ok(Status {
                    message: "Full KVM 操作正在进行，请稍后刷新".into(),
                    ..Status::default()
                }),
            };
            let _ = tx.send(result);
        });
    worker
        .context("无法启动 Full KVM 管理线程")
        .and_then(|_| {
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .context(TIMEOUT)?
        })
        .unwrap_or_else(|error| Status {
            message: error.to_string(),
            ..Status::default()
        })
}

static GATE: Mutex<()> = Mutex::new(());

/// A cheap change hint only. Never grant input access from a service name.
/// A change must go through Package::locate and registered again.
pub fn service_running() -> Option<bool> {
    // SAFETY: read-only SCM handles and fixed service name. Both handles close on drop.
    let scm = Service(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) });
    if scm.0.is_null() {
        return None;
    }
    let service =
        Service(unsafe { OpenServiceW(scm.0, w!("TwinDeskFullKvm"), SERVICE_QUERY_STATUS) });
    if service.0.is_null() {
        return (unsafe { GetLastError() } == ERROR_SERVICE_DOES_NOT_EXIST).then_some(false);
    }
    let mut status = SERVICE_STATUS::default();
    // SAFETY: the handle is open for status queries and status is writable.
    (unsafe { QueryServiceStatus(service.0, &mut status) } != 0)
        .then_some(status.dwCurrentState == SERVICE_RUNNING)
}

/// Check the node independently of the user-mode manager. An unavailable
/// package or a failed --state must not be mistaken for revocation.
pub fn machine_authorized() -> Result<bool> {
    // SAFETY: local read-only SCM handle, closed by Service::drop.
    let scm = Service(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) });
    ensure!(!scm.0.is_null(), UNKNOWN);
    let Some(node) = scm.open(w!("TwinDeskFullKvmNode"))? else {
        return Ok(false);
    };
    let client = env::current_exe().context(UNKNOWN)?;
    let manager = client
        .parent()
        .context(UNKNOWN)?
        .join(r"windows\fullkvm\bin\twindesk-fullkvm.exe");
    let image = node.command()?;
    Ok(image.eq_ignore_ascii_case(&format!(
        "\"{}\" --node \"{}\"",
        manager.display(),
        client.display()
    )))
}

pub fn account() -> Result<String> {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetUserNameW(name: *mut u16, len: *mut u32) -> i32;
    }
    let mut name = [0u16; 257];
    let mut len = name.len() as u32;
    // SAFETY: capacity is in UTF-16 units and includes the final NUL.
    ensure!(
        unsafe { GetUserNameW(name.as_mut_ptr(), &mut len) } != 0 && len > 1,
        UNKNOWN
    );
    Ok(String::from_utf16(&name[..len as usize - 1])?)
}

/// Called after a second local confirmation, never from a wire handler.
/// A removal key comes from the validated service inventory.
pub fn manage_key(stage: Option<&Path>, remove: Option<&str>) -> Result<()> {
    let _guard = GATE
        .try_lock()
        .map_err(|_| anyhow::anyhow!("登录服务正忙"))?;
    let package = Package::locate()?;
    let deadline = Instant::now() + Duration::from_secs(180);
    require_standard_process()?;
    ensure!(package.state(deadline)?.active, "请先启用登录与 UAC 服务");
    let mut command = package.command();
    command.arg("--setup");
    match (stage, remove) {
        (Some(path), None) if path.is_absolute() && path.is_file() => {
            command.arg("unlock-add").arg(path);
        }
        (None, Some(id))
            if (8..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
        {
            command.arg("unlock-remove").arg(id);
        }
        _ => bail!("无效的登记操作"),
    }
    let (code, _) = invoke(&mut command, deadline, 175)?;
    match code {
        0 => Ok(()),
        4 => bail!("Windows 未接受该账户密码，请使用密码而非 PIN"),
        5 => bail!("未获得 Windows 管理员批准"),
        _ => bail!("操作已取消或登记过期，请使用当前账户确认"),
    }
}

fn manage(op: Operation, stage: Option<&Path>, deadline: Instant) -> Result<Status> {
    let package = Package::locate()?;
    let before = package.state(deadline)?;
    let mode = match op {
        Operation::Enable if !before.enabled || before.system => "simple",
        Operation::EnableSystem if !before.system && stage.is_some() => "system",
        Operation::Disable if before.enabled => "off",
        _ => return Ok(before),
    };

    // The settings slot is only consumed for a locally approved machine copy.
    // Only the bundled manager requests Windows approval, once per change.
    require_standard_process()?;
    let (code, _) = invoke(
        package
            .command()
            .args(["--setup", mode])
            .arg(&package.client)
            .arg(stage.unwrap_or_else(|| Path::new("")))
            .arg(&package.client),
        deadline,
        180,
    )?;
    let mut after = package.state(deadline)?;
    match code {
        0 if after.enabled == before.enabled && after.system == before.system => {
            after.message = "Full KVM 状态尚未改变，请稍后刷新".into();
        }
        0 => {}
        5 => after.message = "未获得 Windows 管理员批准".into(),
        _ => after.message = format!("Full KVM 设置失败（退出码 {code}）"),
    }
    Ok(after)
}

/// The upstream service starts the approved executable with a fixed marker.
/// The marker isn't a script to open. Check the OS account and derive the data
/// path independently; a command line or environment variable grants no access.
pub fn machine_directory() -> Result<PathBuf> {
    let package = Package::locate()?;
    let root = package.client.parent().context(PROTECTED)?;
    let mut args = env::args_os().skip(1);
    ensure!(
        args.next().map(PathBuf::from) == Some(root.join(r"shared\fullkvm\headless.js"))
            && args.next().is_none(),
        UNKNOWN
    );
    let mut token = null_mut();
    let mut len = 0;
    #[repr(align(8))]
    struct User([u8; 256]);
    let mut user = User([0; 256]);
    let mut dir = [0u16; MAX_PATH as usize];
    // SAFETY: the aligned, bounded TOKEN_USER buffer owns its SID through
    // the IsWellKnownSid call. The process token handle is closed on return.
    unsafe {
        ensure!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0,
            UNKNOWN
        );
        let token = OwnedHandle::from_raw_handle(token);
        ensure!(
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                user.0.as_mut_ptr().cast(),
                user.0.len() as u32,
                &mut len
            ) != 0,
            UNKNOWN
        );
        let sid = (*user.0.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        ensure!(IsWellKnownSid(sid, WinLocalServiceSid) != 0, UNKNOWN);
        ensure!(
            SHGetFolderPathW(
                null_mut(),
                CSIDL_COMMON_APPDATA as i32,
                null_mut(),
                0,
                dir.as_mut_ptr()
            ) == 0,
            UNKNOWN
        );
    }
    let end = dir.iter().position(|&c| c == 0).context(UNKNOWN)?;
    Ok(PathBuf::from(String::from_utf16(&dir[..end])?).join(r"TwinDesk\machine"))
}

fn require_standard_process() -> Result<()> {
    const ERR: &str = "请以普通用户身份运行 TwinDesk，再通过 Windows UAC 确认更改";
    let mut token = null_mut();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut len = 0;
    // SAFETY: OpenProcessToken returns an owned handle; the output buffer
    // matches TokenElevation and lives through the query.
    unsafe {
        ensure!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0,
            ERR
        );
        let token = OwnedHandle::from_raw_handle(token);
        ensure!(
            GetTokenInformation(
                token.as_raw_handle(),
                TokenElevation,
                (&raw mut elevation).cast(),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            ) != 0
                && elevation.TokenIsElevated == 0,
            ERR
        );
    }
    Ok(())
}

struct Package {
    client: PathBuf,
    manager: PathBuf,
}

impl Package {
    fn locate() -> Result<Self> {
        ensure!(
            env::var_os("TWINDESK_HELPER").is_none() && env::var_os("TWINDESK_PROFILE").is_none(),
            "登录与 UAC 仅支持默认配置目录和随附助手"
        );
        let mut buf = [0u16; MAX_PATH as usize];
        // SAFETY: SHGetFolderPathW takes a MAX_PATH buffer. Do not trust
        // ProgramFiles, TWINDESK_HELPER, or a developer checkout's helpers.
        let hr = unsafe {
            SHGetFolderPathW(
                null_mut(),
                CSIDL_PROGRAM_FILES as i32,
                null_mut(),
                0,
                buf.as_mut_ptr(),
            )
        };
        ensure!(hr == 0, PROTECTED);
        let end = buf.iter().position(|&c| c == 0).context(PROTECTED)?;
        let base = PathBuf::from(String::from_utf16(&buf[..end]).context(PROTECTED)?);
        ensure!(
            base.is_absolute()
                && matches!(base.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_))),
            PROTECTED
        );
        let client = env::current_exe().context(PROTECTED)?;
        let root = client.parent().context(PROTECTED)?;
        ensure!(
            root != base.as_path()
                && root.starts_with(&base)
                && matches!(
                    client.file_name().and_then(|n| n.to_str()),
                    Some("twindesk-desktop.exe" | "TwinDesk.exe")
                ),
            PROTECTED
        );
        let manager = root.join(r"windows\fullkvm\bin\twindesk-fullkvm.exe");
        let agent = root.join(r"windows-helper\bin\macshare-winhelper-agent.exe");
        let helper = root.join(r"helpers\macshare-winhelper.exe");
        let provider = root.join(r"windows\fullkvm\bin\TwinDeskUnlock.dll");
        let trusted = TrustedInstaller::new()?;
        trusted.check(&base, true)?;
        for file in [&client, &manager, &agent, &helper, &provider] {
            let mut path = base.clone();
            for part in file.strip_prefix(&base).context(PROTECTED)?.components() {
                let Component::Normal(name) = part else {
                    bail!(PROTECTED)
                };
                path.push(name);
                trusted.check(&path, path != *file)?;
            }
            // Keep DOS paths for the .NET client image check. Reject aliases,
            // links and redirected paths rather than using their targets.
            let real = fs::canonicalize(file).context(PROTECTED)?;
            let dos = real
                .to_str()
                .and_then(|p| p.strip_prefix(r"\\?\"))
                .context(PROTECTED)?;
            ensure!(Some(dos) == file.to_str(), PROTECTED);
        }
        ensure!(
            !root
                .join("resources/app.asar")
                .try_exists()
                .context(PROTECTED)?
                && !root
                    .join("resources/app/package.json")
                    .try_exists()
                    .context(PROTECTED)?
                && (client == root.join("TwinDesk.exe")
                    || !root.join("TwinDesk.exe").try_exists().context(PROTECTED)?),
            CONFLICT
        );
        Ok(Self { client, manager })
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.manager);
        command
            .current_dir(self.manager.parent().unwrap())
            .env_remove("TWINDESK_HELPER")
            .env_remove("TWINDESK_PROFILE")
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn state(&self, deadline: Instant) -> Result<Status> {
        #[derive(Deserialize)]
        struct State {
            mode: String,
            active: bool,
            node: bool,
        }
        let (code, child) = invoke(
            self.command().arg("--state").stdout(Stdio::piped()),
            deadline,
            10,
        )?;
        ensure!(code == 0, "无法读取 Full KVM 状态（退出码 {code}）");
        let mut buf = [0u8; 1024];
        let (mut read, mut available) = (0, 0);
        // SAFETY: snapshot the tiny JSON after exit, without waiting for
        // EOF on a pipe that another process might still hold open.
        let ok = unsafe {
            PeekNamedPipe(
                child.stdout.as_ref().context(UNKNOWN)?.as_raw_handle(),
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut read,
                &mut available,
                null_mut(),
            )
        };
        ensure!(ok != 0 && read == available, UNKNOWN);
        let state: State = serde_json::from_slice(&buf[..read as usize]).context(UNKNOWN)?;
        let (enabled, system) = self.registered()?;
        ensure!(
            matches!(
                (state.mode.as_str(), enabled, system),
                ("off", false, false) | ("simple", true, false) | ("system", true, true)
            ) && (!state.active || enabled)
                && (!state.node || system),
            UNKNOWN
        );
        Ok(Status {
            available: true,
            enabled,
            system,
            node_running: state.node,
            active: state.active,
            busy: false,
            message: match (enabled, state.active, system) {
                (false, _, _) => "已关闭",
                (true, false, _) => "服务已安装，当前未运行",
                (true, true, false) => "已登录模式正在运行",
                (true, true, true) => "已启用登录屏幕和 UAC",
            }
            .into(),
        })
    }

    // Both setup modes can remove the node, even when --state says "off".
    // Only ERROR_SERVICE_DOES_NOT_EXIST proves absence. Never parse a shell
    // command: the original installer stores exactly one quoted image path.
    fn registered(&self) -> Result<(bool, bool)> {
        // SAFETY: local SCM, query-only handles, closed before any setup.
        let scm = Service(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) });
        ensure!(!scm.0.is_null(), UNKNOWN);
        let node = scm.open(w!("TwinDeskFullKvmNode"))?;
        let Some(service) = scm.open(w!("TwinDeskFullKvm"))? else {
            ensure!(node.is_none(), CONFLICT);
            return Ok((false, false));
        };
        let manager = format!("\"{}\"", self.manager.display());
        ensure!(service.command()? == manager, CONFLICT);
        if let Some(node) = &node {
            ensure!(
                node.command()? == format!("{manager} --node \"{}\"", self.client.display()),
                CONFLICT
            );
        }
        Ok((true, node.is_some()))
    }
}

struct Service(SC_HANDLE);

impl Service {
    fn command(&self) -> Result<String> {
        // QueryServiceConfigW has an 8 KiB upper bound, including strings.
        #[repr(align(8))]
        struct Buffer([u16; 4096]);
        let mut buf = Buffer([0; 4096]);
        let config = buf.0.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
        let mut needed = 0;
        // SAFETY: the aligned buffer holds the structure and all its strings.
        let image = unsafe {
            ensure!(
                QueryServiceConfigW(self.0, config, 8192, &mut needed) != 0,
                UNKNOWN
            );
            ensure!(
                (*config).dwServiceType == SERVICE_WIN32_OWN_PROCESS,
                CONFLICT
            );
            (*config).lpBinaryPathName
        };
        let offset = image
            .addr()
            .checked_sub(buf.0.as_ptr().addr())
            .context(UNKNOWN)?;
        ensure!(offset % 2 == 0, UNKNOWN);
        let words = buf.0.get(offset / 2..).context(UNKNOWN)?;
        let end = words.iter().position(|&c| c == 0).context(UNKNOWN)?;
        String::from_utf16(&words[..end]).context(UNKNOWN)
    }
    fn open(&self, name: PCWSTR) -> Result<Option<Self>> {
        // SAFETY: callers supply static, nul-terminated service names.
        let handle = unsafe { OpenServiceW(self.0, name, SERVICE_QUERY_CONFIG) };
        if handle.is_null() {
            ensure!(
                unsafe { GetLastError() } == ERROR_SERVICE_DOES_NOT_EXIST,
                UNKNOWN
            );
            return Ok(None);
        }
        Ok(Some(Self(handle)))
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseServiceHandle(self.0) };
        }
    }
}

fn invoke(command: &mut Command, deadline: Instant, seconds: u64) -> Result<(i32, Child)> {
    let end = deadline.min(Instant::now() + Duration::from_secs(seconds));
    ensure!(Instant::now() < end, TIMEOUT);
    let mut child = command.spawn().context("无法启动 Full KVM 管理程序")?;
    let ms = end.saturating_duration_since(Instant::now()).as_millis() as u32;
    // SAFETY: Child owns the process handle throughout this bounded wait.
    if unsafe { WaitForSingleObject(child.as_raw_handle(), ms) } != WAIT_OBJECT_0 {
        let _ = child.kill();
        bail!(TIMEOUT);
    }
    let code = child
        .try_wait()?
        .and_then(|exit| exit.code())
        .context(UNKNOWN)?;
    Ok((code, child))
}

struct LocalMemory(HLOCAL);

impl Drop for LocalMemory {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

// Check the entire package path, including the binaries themselves: a
// Program Files subdirectory can have relaxed permissions. Never edit ACLs.
struct TrustedInstaller {
    sid: LocalMemory,
}

impl TrustedInstaller {
    fn new() -> Result<Self> {
        let mut sid = null_mut();
        let name = w!("S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464");
        // SAFETY: Windows allocates the SID for the lifetime of LocalMemory.
        ensure!(
            unsafe { ConvertStringSidToSidW(name, &mut sid) } != 0,
            PROTECTED
        );
        Ok(Self {
            sid: LocalMemory(sid),
        })
    }

    fn check(&self, path: &Path, directory: bool) -> Result<()> {
        let meta = fs::symlink_metadata(path).context(PROTECTED)?;
        ensure!(
            meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
                && if directory {
                    meta.is_dir()
                } else {
                    meta.is_file()
                },
            PROTECTED
        );
        let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let (mut owner, mut acl, mut descriptor) = (null_mut(), null_mut(), null_mut());
        // SAFETY: owner, DACL and ACEs point into the OS security descriptor.
        // Keep it alive until all the read-only queries have completed.
        unsafe {
            let error = GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut acl,
                null_mut(),
                &mut descriptor,
            );
            ensure!(error == 0, PROTECTED);
            let _descriptor = LocalMemory(descriptor);
            let trusted = |sid: PSID| {
                IsWellKnownSid(sid, WinLocalSystemSid) != 0
                    || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
                    || EqualSid(sid, self.sid.0) != 0
            };
            ensure!(!owner.is_null() && trusted(owner), PROTECTED);
            ensure!(!acl.is_null() && IsValidAcl(acl) != 0, PROTECTED);
            const WRITE: u32 = GENERIC_ALL
                | GENERIC_WRITE
                | WRITE_DAC
                | WRITE_OWNER
                | DELETE
                | FILE_WRITE_DATA
                | FILE_APPEND_DATA
                | FILE_DELETE_CHILD
                | FILE_WRITE_EA
                | FILE_WRITE_ATTRIBUTES;
            for index in 0..(*acl).AceCount {
                let mut raw = null_mut();
                ensure!(GetAce(acl, index.into(), &mut raw) != 0, PROTECTED);
                let header = *raw.cast::<ACE_HEADER>();
                if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0
                    || u32::from(header.AceType) == ACCESS_DENIED_ACE_TYPE
                {
                    continue;
                }
                ensure!(
                    u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE,
                    PROTECTED
                );
                let ace = raw.cast::<ACCESS_ALLOWED_ACE>();
                if (*ace).Mask & WRITE != 0 {
                    ensure!(trusted(addr_of_mut!((*ace).SidStart).cast()), PROTECTED);
                }
            }
        }
        Ok(())
    }
}
