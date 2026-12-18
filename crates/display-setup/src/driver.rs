//! Adapted from VddSwitch src/{display,driver}.rs, MIT, © 2026 xjfyt. See LICENSE-VddSwitch.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Devices::DeviceAndDriverInstallation::*,
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_DELETE_ON_CLOSE},
    System::{
        Registry::REG_MULTI_SZ,
        SystemInformation,
        Threading::{GetCurrentProcess, IsWow64Process2},
    },
};

#[cfg(target_arch = "aarch64")]
const MACHINE: u16 = SystemInformation::IMAGE_FILE_MACHINE_ARM64;
#[cfg(target_arch = "x86_64")]
const MACHINE: u16 = SystemInformation::IMAGE_FILE_MACHINE_AMD64;

macro_rules! payload {
    ($name:literal) => {{
        #[cfg(target_arch = "aarch64")]
        let bytes = include_bytes!(concat!("../mttvdd/arm64/", $name));
        #[cfg(target_arch = "x86_64")]
        let bytes = include_bytes!(concat!("../mttvdd/x64/", $name));
        bytes.as_slice()
    }};
}

fn check(ok: i32, action: &str) -> Result<()> {
    if ok == 0 {
        return Err(io::Error::last_os_error()).context(action.to_owned());
    }
    Ok(())
}

fn is_mtt_hardware(ids: &[u16]) -> bool {
    ids.split(|&c| c == 0)
        .take_while(|id| !id.is_empty())
        .map(String::from_utf16_lossy)
        .any(|id| id.eq_ignore_ascii_case(r"ROOT\MTTVDD") || id.eq_ignore_ascii_case("MTTVDD"))
}

fn is_mtt_node(node: u32) -> Result<bool> {
    let mut len = 0;
    let size = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            node,
            CM_DRP_HARDWAREID,
            null_mut(),
            null_mut(),
            &mut len,
            0,
        )
    };
    if matches!(
        size,
        CR_NO_SUCH_VALUE | CR_NO_SUCH_DEVNODE | CR_INVALID_DEVNODE
    ) {
        return Ok(false);
    }
    ensure!(
        matches!(size, CR_SUCCESS | CR_BUFFER_SMALL),
        "读取硬件 ID 长度失败（0x{size:X}）"
    );
    if len == 0 {
        return Ok(false);
    }
    let mut ids = vec![0u16; (len as usize).div_ceil(size_of::<u16>())];
    let mut kind = 0;
    let code = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            node,
            CM_DRP_HARDWAREID,
            &mut kind,
            ids.as_mut_ptr().cast(),
            &mut len,
            0,
        )
    };
    if matches!(
        code,
        CR_NO_SUCH_VALUE | CR_NO_SUCH_DEVNODE | CR_INVALID_DEVNODE
    ) {
        return Ok(false);
    }
    ensure!(code == CR_SUCCESS, "读取硬件 ID 失败（0x{code:X}）");
    Ok(kind == REG_MULTI_SZ && is_mtt_hardware(&ids[..(len as usize / size_of::<u16>())]))
}

fn present_display_ids() -> Result<Vec<u16>> {
    let class = wide("{4d36e968-e325-11ce-bfc1-08002be10318}");
    let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;
    for _ in 0..3 {
        let mut len = 0;
        let code = unsafe { CM_Get_Device_ID_List_SizeW(&mut len, class.as_ptr(), flags) };
        ensure!(code == CR_SUCCESS, "读取显示适配器数量失败（0x{code:X}）");
        let mut ids = vec![0u16; len.max(1) as usize];
        let code =
            unsafe { CM_Get_Device_ID_ListW(class.as_ptr(), ids.as_mut_ptr(), len.max(1), flags) };
        if code == CR_BUFFER_SMALL {
            continue;
        }
        ensure!(code == CR_SUCCESS, "枚举显示适配器失败（0x{code:X}）");
        return Ok(ids);
    }
    anyhow::bail!("显示适配器列表正在变化，请重新检测")
}

struct DeviceList(HDEVINFO);

impl Drop for DeviceList {
    fn drop(&mut self) {
        unsafe {
            SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn register_device(inf: &Path) -> Result<bool> {
    // Stage before creating the root device so Windows can bind it on first start.
    let name = wide(inf);
    check(
        unsafe {
            SetupCopyOEMInfW(
                name.as_ptr(),
                null(),
                SPOST_PATH,
                0,
                null_mut(),
                0,
                null_mut(),
                null_mut(),
            )
        },
        "Windows 未能预安装内置 MttVDD 驱动",
    )?;
    let class = GUID_DEVCLASS_DISPLAY;
    let handle = unsafe { SetupDiCreateDeviceInfoList(&class, null_mut()) };
    check((handle != -1).into(), "创建显示设备列表失败")?;
    let list = DeviceList(handle);
    let mut data = SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    };
    let name = wide("MttVDD");
    // SPDRP_HARDWAREID is REG_MULTI_SZ, with a second terminating NUL.
    let hardware = wide("Root\\MttVDD\0");
    let mut reboot = 0;
    unsafe {
        check(
            SetupDiCreateDeviceInfoW(
                list.0,
                name.as_ptr(),
                &class,
                null(),
                null_mut(),
                DICD_GENERATE_ID,
                &mut data,
            ),
            "创建虚拟显示设备失败",
        )?;
        check(
            SetupDiSetDeviceRegistryPropertyW(
                list.0,
                &mut data,
                SPDRP_HARDWAREID,
                hardware.as_ptr().cast(),
                size_of_val(hardware.as_slice()) as u32,
            ),
            "写入 MttVDD 硬件 ID 失败",
        )?;
        check(
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, list.0, &data),
            "注册 MttVDD 失败",
        )?;
        // Only bind the newly registered node, using the best matching staged driver.
        if DiInstallDevice(null_mut(), list.0, &data, null(), 0, &mut reboot) == 0 {
            let error = io::Error::last_os_error();
            if SetupDiCallClassInstaller(DIF_REMOVE, list.0, &data) == 0 {
                let cleanup = io::Error::last_os_error();
                anyhow::bail!("绑定驱动失败（{error}），移除新设备失败（{cleanup}）");
            }
            return Err(error).context("Windows 未能安装内置 MttVDD 驱动");
        }
    }
    Ok(reboot != 0)
}

pub fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

fn installed() -> Result<bool> {
    let ids = present_display_ids()?;
    for id in ids
        .split_inclusive(|&c| c == 0)
        .take_while(|id| id.len() > 1)
    {
        ensure!(id.last() == Some(&0), "显示适配器列表格式错误");
        let mut node = 0;
        let result =
            unsafe { CM_Locate_DevNodeW(&mut node, id.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) };
        ensure!(result == CR_SUCCESS, "显示适配器发生变化，请重试");
        if is_mtt_node(node)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn plain(path: &Path, directory: bool) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && if directory {
                meta.is_dir()
            } else {
                meta.is_file()
            },
        "不支持的路径 {}",
        path.display()
    );
    Ok(())
}

fn prepare_files(root: &Path, settings_dir: &Path) -> Result<()> {
    plain(root, true)?;
    for (name, data) in [
        ("MttVDD.inf", payload!("MttVDD.inf")),
        ("MttVDD.dll", payload!("MttVDD.dll")),
        ("mttvdd.cat", payload!("mttvdd.cat")),
    ] {
        File::create_new(root.join(name))?.write_all(data)?;
    }
    // MttVDD reads a fixed, machine-wide XML shared with VddSwitch.
    if let Err(error) = fs::create_dir(settings_dir)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error.into());
    }
    plain(settings_dir, true)?;
    let xml = settings_dir.join("vdd_settings.xml");
    if xml.try_exists()? {
        return plain(&xml, false);
    }
    let mut temp = tempfile::NamedTempFile::new_in(settings_dir)?;
    temp.write_all(payload!("vdd_settings.xml"))?;
    temp.persist_noclobber(&xml)
        .context("无法创建默认显示配置")?;
    Ok(())
}

pub fn install() -> Result<&'static str> {
    let (mut process, mut native) = (0, 0);
    check(
        unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) },
        "无法识别 Windows 架构",
    )?;
    ensure!(native == MACHINE, "请安装与 Windows 架构匹配的 TwinDesk");
    let exe = std::env::current_exe()?;
    let base = exe.parent().context("找不到安装目录")?;
    plain(base, true)?;
    // Serialize local installers. The only inputs are the embedded native payload.
    let _lock = File::options()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(base.join(".mttvdd-install.lock"))
        .context("无法独占安装目录，请等待其他安装完成")?;
    let exists = "已有 MttVDD 设备，未作更改。请在影音页刷新。已有 VddSwitch 时请检查其切换策略。\nMttVDD already present. No changes made.";
    if installed()? {
        return Ok(exists);
    }
    let staging = tempfile::Builder::new()
        .prefix(".mttvdd-")
        .tempdir_in(base)?;
    prepare_files(staging.path(), Path::new(r"C:\VirtualDisplayDriver"))?;
    if installed()? {
        return Ok(exists);
    }
    if register_device(&staging.path().join("MttVDD.inf"))? {
        return Ok("Windows 要求重启后再刷新显示器。\nRestart Windows and refresh displays.");
    }
    Ok(
        "设备已注册。请在 Windows 显示设置中检查扩展模式，再回到影音页刷新。\nDevice registered. Check Extend mode in Windows Display Settings, then refresh.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_hardware_ids_are_reused() {
        assert!(is_mtt_hardware(&wide("ABC\0Root\\MttVDD\0")));
        assert!(is_mtt_hardware(&wide("mttvdd\0")));
        assert!(!is_mtt_hardware(&wide("ROOT\\MTTVDD2\0")));
    }

    #[test]
    fn offline_payload_preserves_existing_configuration() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let settings = tmp.path().join("settings");
        let xml = settings.join("vdd_settings.xml");
        for run in 0..2 {
            let stage = tempfile::tempdir_in(tmp.path())?;
            prepare_files(stage.path(), &settings)?;
            let data = fs::read(stage.path().join("MttVDD.dll"))?;
            let pe = u32::from_le_bytes(data[60..64].try_into()?) as usize;
            assert_eq!(&data[pe..pe + 4], b"PE\0\0");
            assert_eq!(&data[pe + 4..pe + 6], &MACHINE.to_le_bytes());
            if run == 0 {
                assert!(fs::read_to_string(&xml)?.contains("<count>1</count>"));
                fs::write(&xml, "custom")?;
            }
        }
        assert_eq!(fs::read_to_string(xml)?, "custom");
        Ok(())
    }
}
