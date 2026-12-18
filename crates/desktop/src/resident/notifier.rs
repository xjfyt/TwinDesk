//! One StatusNotifierItem and its menu on the desktop session bus. Neither
//! bus I/O nor image decoding runs inside the GPUI event loop.
use flume::{Receiver, Sender};
use std::{collections::HashMap, time::Duration};
use zbus::{
    blocking::{Connection, Proxy, connection::Builder},
    zvariant::{ObjectPath, Value},
};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "/StatusNotifierItem";
const MENU: &str = "/MenuBar";
pub(super) type Labels = [&'static str; 3];

#[derive(Debug, PartialEq)]
pub(super) enum Event {
    Ready(bool),
    Show,
    General,
    Quit,
}

type Pixels = Vec<(i32, i32, Vec<u8>)>;

struct Item {
    events: Sender<Event>,
    pixels: Pixels,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        "TwinDesk"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "TwinDesk"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn window_id(&self) -> u32 {
        0
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Pixels {
        self.pixels.clone()
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str(MENU).unwrap()
    }
    #[zbus(property)]
    fn tool_tip(&self) -> (&str, Pixels, &str, &str) {
        ("", Vec::new(), "TwinDesk", "")
    }
    fn activate(&self, _x: i32, _y: i32) {
        let _ = self.events.try_send(Event::Show);
    }
    fn secondary_activate(&self, _x: i32, _y: i32) {
        let _ = self.events.try_send(Event::General);
    }
    fn context_menu(&self, _x: i32, _y: i32) {
        // For panels without the D-Bus menu renderer.
        let _ = self.events.try_send(Event::Show);
    }
    fn scroll(&self, _delta: i32, _orientation: &str) {}
}

struct Menu {
    labels: Labels,
    events: Sender<Event>,
}

type Props = HashMap<String, Value<'static>>;
type Layout = (i32, Props, Vec<Value<'static>>);

impl Menu {
    fn props(&self, id: i32, names: &[String]) -> Props {
        let mut props = Props::new();
        match id {
            0 => {
                props.insert("children-display".into(), Value::from("submenu"));
            }
            1..=3 => {
                props.insert("label".into(), Value::from(self.labels[(id - 1) as usize]));
                props.insert("enabled".into(), Value::from(true));
                props.insert("visible".into(), Value::from(true));
            }
            _ => {}
        }
        if !names.is_empty() {
            props.retain(|key, _| names.contains(key));
        }
        props
    }
    fn click(&self, id: i32, kind: &str) {
        if kind != "clicked" {
            return;
        }
        let action = match id {
            1 => Event::Show,
            2 => Event::General,
            3 => Event::Quit,
            _ => return,
        };
        let _ = self.events.try_send(action);
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        4
    }
    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(&self, parent: i32, depth: i32, names: Vec<String>) -> (u32, Layout) {
        let children = if parent == 0 && depth != 0 {
            (1..=3)
                .map(|id| Value::from((id, self.props(id, &names), Vec::<Value>::new())))
                .collect()
        } else {
            Vec::new()
        };
        (1, (parent, self.props(parent, &names), children))
    }
    fn get_group_properties(&self, ids: Vec<i32>, names: Vec<String>) -> Vec<(i32, Props)> {
        (0..=3)
            .filter(|id| ids.is_empty() || ids.contains(id))
            .map(|id| (id, self.props(id, &names)))
            .collect()
    }
    fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<Value<'static>> {
        self.props(id, &[])
            .remove(name)
            .ok_or_else(|| zbus::fdo::Error::UnknownProperty(name.into()))
    }
    fn event(&self, id: i32, kind: &str, _data: Value<'_>, _time: u32) {
        self.click(id, kind);
    }
    fn event_group(&self, events: Vec<(i32, String, Value<'_>, u32)>) -> Vec<i32> {
        for (id, kind, _, _) in events {
            self.click(id, &kind);
        }
        Vec::new()
    }
    fn about_to_show(&self, _id: i32) -> bool {
        false
    }
    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }
}

fn open(labels: Labels, events: Sender<Event>, pixels: Pixels) -> zbus::Result<Connection> {
    Builder::session()?
        .method_timeout(Duration::from_secs(2))
        .serve_at(
            ITEM,
            Item {
                events: events.clone(),
                pixels,
            },
        )?
        .serve_at(MENU, Menu { labels, events })?
        .build()
}

fn check(connection: &Connection) -> zbus::Result<bool> {
    // Fresh uncached properties detect both watcher restarts and panels
    // disappearing while the watcher itself continues running.
    let watcher: Proxy<'_> = zbus::blocking::proxy::Builder::new(connection)
        .destination(WATCHER)?
        .path(WATCHER_PATH)?
        .interface(WATCHER)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()?;
    if !watcher.get_property::<bool>("IsStatusNotifierHostRegistered")? {
        return Ok(false);
    }
    let Some(unique) = connection.unique_name() else {
        return Ok(false);
    };
    let expected = format!("{unique}{ITEM}");
    let present = || -> zbus::Result<bool> {
        let registered: Vec<String> = watcher.get_property("RegisteredStatusNotifierItems")?;
        Ok(registered.contains(&expected))
    };
    if !present()? {
        // Register by object path, so the watcher uses our unique bus name.
        watcher.call::<_, _, ()>("RegisterStatusNotifierItem", &ITEM)?;
        return present();
    }
    Ok(true)
}

pub(super) fn run(mut labels: Labels, changes: Receiver<Labels>, events: Sender<Event>) {
    let Some((mut rgba, w, h)) = super::icon::rgba() else {
        return;
    };
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.rotate_right(1); // SNI requires ARGB in network byte order.
    }
    let pixels = vec![(w as i32, h as i32, rgba)];
    let mut bus = None;
    let mut last = None;
    loop {
        if bus.is_none() {
            bus = open(labels, events.clone(), pixels.clone()).ok();
        }
        let ready = match bus.as_ref().map(check) {
            Some(Ok(ready)) => ready,
            _ => {
                bus = None;
                false
            }
        };
        if last != Some(ready) {
            if events.send(Event::Ready(ready)).is_err() {
                break;
            }
            last = Some(ready);
        }
        match changes.recv_timeout(Duration::from_secs(if ready { 4 } else { 8 })) {
            Ok(new) if new != labels => {
                labels = new;
                bus = None;
                last = None;
            }
            Err(flume::RecvTimeoutError::Disconnected) => break,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dbus_menu_only_dispatches_known_clicks() {
        let (events, received) = flume::bounded(4);
        let menu = Menu {
            labels: ["Show", "Settings", "Quit"],
            events,
        };
        let (_, (_, _, children)) = menu.get_layout(0, -1, vec![]);
        assert_eq!(children.len(), 3);
        menu.click(3, "hovered");
        menu.click(4, "clicked");
        menu.click(1, "clicked");
        menu.click(2, "clicked");
        menu.click(3, "clicked");
        assert_eq!(
            received.drain().collect::<Vec<_>>(),
            [Event::Show, Event::General, Event::Quit]
        );
    }
}
