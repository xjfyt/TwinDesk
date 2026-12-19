use super::{
    Desktop,
    menu::{self, Command},
};
use crate::{Page, i18n::tr};
use gpui_kit::{Context, KeyBinding, Menu, MenuItem, Window, actions, gpui};
use objc2::{available, rc::autoreleasepool};
use objc2_foundation::NSBundle;
use objc2_service_management::{SMAppService, SMAppServiceStatus};

actions!(resident, [CloseWindow, Quit]);

#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = resident, no_json)]
struct Go(i32);

pub(super) fn app_menu(window: &Window, cx: &mut Context<Desktop>) {
    // Keyboard close must use the same policy as the red window button.
    let desktop = cx.weak_entity();
    let cx: &mut gpui::App = cx;
    let navigation = desktop.clone();
    cx.on_action(move |go: &Go, cx| {
        let _ = navigation.update(cx, |app, cx| match menu::command(go.0) {
            Some(Command::Open(page)) => app.tray_open(page, cx),
            Some(Command::Home) => app.tray_home(cx),
            _ => {}
        });
    });
    let close = move |cx: &gpui::App| {
        if desktop
            .read_with(cx, |app, _| app.keep_running())
            .unwrap_or(false)
        {
            cx.hide();
        } else {
            cx.quit();
        }
    };
    window.on_window_should_close(cx, {
        let close = close.clone();
        move |_, cx| {
            close(cx);
            false
        }
    });
    cx.on_action(move |_: &CloseWindow, cx| close(cx));
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.bind_keys([
        KeyBinding::new("cmd-,", Go(menu::GENERAL), None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-q", Quit, None),
    ]);
    set_menus(cx);
}

pub(super) fn set_menus(cx: &gpui::App) {
    let pages = menu::ITEMS.into_iter().filter_map(|(id, label, cmd)| {
        if matches!(cmd, Command::Open(page) if page != Page::General) {
            Some(MenuItem::action(tr(label), Go(id)))
        } else {
            None
        }
    });
    cx.set_menus([
        Menu::new("TwinDesk").items([
            MenuItem::action(tr("通用设置…"), Go(menu::GENERAL)),
            MenuItem::action(tr("返回本机"), Go(menu::HOME)),
            MenuItem::separator(),
            MenuItem::action(tr("关闭窗口"), CloseWindow),
            MenuItem::action(tr("退出 TwinDesk"), Quit),
        ]),
        Menu::new(tr("前往")).items(pages),
    ]);
}

fn with_service<T>(f: impl FnOnce(&SMAppService) -> Result<T, String>) -> Result<T, String> {
    autoreleasepool(|_| {
        if !available!(macos = 13.0) {
            return Err("登录启动需要 macOS 13 或更高版本。".into());
        }
        let bundle = NSBundle::mainBundle();
        if !bundle.bundlePath().to_string().ends_with(".app")
            || bundle
                .bundleIdentifier()
                .is_none_or(|id| id.to_string() != "org.twindesk.rust")
        {
            return Err("请从打包的 TwinDesk.app 中设置登录启动。".into());
        }
        // SAFETY: ServiceManagement's main-app APIs require macOS 13+ and
        // the calling app's bundle. The retained object stays on this thread.
        let service = unsafe { SMAppService::mainAppService() };
        f(&service)
    })
}

pub(super) fn login() -> Result<(bool, Option<&'static str>), String> {
    with_service(|service| {
        // SAFETY: with_service checks availability and holds the receiver.
        match unsafe { service.status() } {
            SMAppServiceStatus::NotRegistered => Ok((false, None)),
            SMAppServiceStatus::Enabled => Ok((true, None)),
            // Keep the registration removable even while macOS blocks it.
            SMAppServiceStatus::RequiresApproval => Ok((
                true,
                Some(
                    "已注册但尚未获准。请在「系统设置 → 通用 → 登录项」中允许，或关闭此开关撤销。",
                ),
            )),
            _ => Err("系统找不到登录项，请检查应用位置和签名。".into()),
        }
    })
}

pub(super) fn set_login(enabled: bool) -> Result<(), String> {
    with_service(|service| {
        // SAFETY: both operations apply only to the caller's main bundle.
        unsafe {
            if enabled {
                service.registerAndReturnError()
            } else {
                service.unregisterAndReturnError()
            }
        }
        .map_err(|error| error.localizedDescription().to_string())
    })
}
