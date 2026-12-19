//! Compatible with TwinDesk's twindesk://pair links. Share only discovery
//! data. Never put a credential, wired nonce or verification code in a QR.
use super::*;
use qrcode::{Color, QrCode};
use std::net::Ipv4Addr;
use twindesk_runtime::View;
use twindesk_session::discovery::mobile_target;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Primary,
    Phone,
    Tablet,
}

pub(super) struct Invite<'a> {
    address: (&'a str, &'a str, u16),
    role: Role,
    ips: &'a [Ipv4Addr],
}

fn visible(v: &View) -> bool {
    v.port != 0
        && !v.identity.is_empty()
        && v.pairing_loaded
        && !v.settings.direct_only
        && v.mode == Mode::Home
        && !v.alternate_input
        && v.presentation_until.is_none()
        && !v.usb_opening
        && v.code.is_none()
        && !v.professional.busy
        && v.addresses.iter().any(|ip| mobile_target(*ip))
}

pub(super) fn primary(v: &View) -> Option<Invite<'_>> {
    (visible(v) && v.paired.is_none() && v.peer.is_none() && !v.phone.active && !v.tablet_active)
        .then_some(Invite {
            address: (&v.identity, &v.name, v.port),
            role: Role::Primary,
            ips: &v.addresses,
        })
}

pub(super) fn invitation<'a>(v: &'a View, extra: Option<&'a View>) -> Option<Invite<'a>> {
    if !visible(v) || !v.settings.multi_device {
        return None;
    }
    let phone = &v.phone;
    if phone.active && phone.peer.is_none() {
        let (id, name, port) = phone.pairing_address.as_ref()?;
        if phone.code.is_some()
            || phone.paired.is_some()
            || (v.tablet_active && !v.tablet_connected)
        {
            return None;
        }
        return Some(Invite {
            address: (id, name, *port),
            role: Role::Phone,
            ips: &v.addresses,
        });
    }
    let peer = extra?;
    (v.tablet_active
        && !v.tablet_connected
        && v.peer.is_some()
        && peer.tablet
        && !peer.tablet_usb
        && peer.port != 0
        && !peer.identity.is_empty()
        && peer.peer.is_none()
        && peer.code.is_none()
        && peer.paired.is_none()
        && v.tablet_paired.is_none())
    .then_some(Invite {
        address: (&peer.identity, &peer.name, peer.port),
        role: Role::Tablet,
        ips: &v.addresses,
    })
}

fn encode(input: &str) -> String {
    use std::fmt::Write;
    let mut result = String::new();
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            result.push(b as char);
        } else {
            let _ = write!(result, "%{b:02X}");
        }
    }
    result
}

// A complete quiet zone and integer module sizes work on both light and dark
// backgrounds. The toolkit receives only the image, never a clickable URL.
fn render(url: &str) -> Option<(Vec<u8>, usize)> {
    let qr = QrCode::new(url.as_bytes()).ok()?;
    let width = qr.width();
    let scale = (256 / (width + 8)).min(5);
    if scale < 2 {
        return None;
    }
    let side = (width + 8) * scale;
    let mut pixels = vec![255u8; side * side];
    for (i, color) in qr.to_colors().into_iter().enumerate() {
        if color == Color::Dark {
            let first = ((i / width + 4) * side + i % width + 4) * scale;
            for y in 0..scale {
                let start = first + y * side;
                pixels[start..start + scale].fill(0);
            }
        }
    }
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, side as u32, side as u32);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        let mut out = encoder.write_header().ok()?;
        out.write_image_data(&pixels).ok()?;
        out.finish().ok()?;
    }
    Some((bytes, side))
}

impl Invite<'_> {
    fn url(&self) -> Option<String> {
        let (id, name, port) = self.address;
        if id.is_empty() || id.len() > 64 || port == 0 {
            return None;
        }
        let mut ips = Vec::new();
        // Phones probe at most six addresses. Prefer Wi-Fi over cable-only adapters.
        for link_local in [false, true] {
            for &ip in self.ips {
                if ips.len() < 6
                    && mobile_target(ip)
                    && ip.is_link_local() == link_local
                    && !ips.contains(&ip)
                {
                    ips.push(ip);
                }
            }
        }
        if ips.is_empty() {
            return None;
        }
        let addresses = ips
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let name = &name[..name.floor_char_boundary(48.min(name.len()))];
        Some(format!(
            "twindesk://pair?id={}&n={}&a={addresses}&p={port}",
            encode(id),
            encode(name)
        ))
    }

    pub(super) fn panel(self, dark: bool, window: &mut Window, cx: &mut Context<Desktop>) -> Div {
        let description = match self.role {
            Role::Primary => "手机或平板将作为主设备。已有电脑主连接时，请在「多设备」中单独邀请。",
            Role::Phone => "仅限已邀请的手机连接文件通道，不会替换主设备。",
            Role::Tablet => "仅限已邀请的 Android 平板连接，不会替换主设备。",
        };
        let Some(url) = self.url() else { return div() };
        let expanded = window.use_keyed_state(format!("pair-qr-open-{url}"), cx, |_, _| false);
        let open = *expanded.read(cx);
        let mut panel = card(dark).child(
            line()
                .flex_wrap()
                .child(details(
                    dark,
                    match self.role {
                        Role::Primary => "手机或平板",
                        Role::Phone | Role::Tablet => "扫码配对",
                    },
                    description,
                ))
                .child(
                    button(
                        "pair-qr-toggle",
                        if open {
                            "收起二维码"
                        } else {
                            "显示二维码"
                        },
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        expanded.update(cx, |value, _| *value = !*value);
                        cx.notify();
                    })),
                ),
        );
        if open {
            // Drop the image and query on navigation, closing or route changes.
            let image = window.use_keyed_state("pair-qr-image", cx, |_, _| {
                let (bytes, side) = render(&url)?;
                Some((
                    Arc::new(Image::from_bytes(ImageFormat::Png, bytes)),
                    side as f32,
                ))
            });
            panel = panel.child(divider(dark));
            if let Some((data, size)) = image.read(cx) {
                panel = panel.child(line().flex_wrap()
                    .child(img(data.clone()).flex_none().size(px(*size)).object_fit(ObjectFit::Contain))
                    .child(div().v_flex().flex_1().min_w(px(184.)).gap(px(8.))
                        .child(tr("在同一局域网内，用手机或平板的 TwinDesk 扫码。"))
                        .child(tr("首次配对请核对两端六位数字，完全相同后再分别确认。若未显示数字，请取消并改用附近设备。"))
                        .child(hint(dark, "二维码只包含设备名称、标识和局域网地址。请勿公开分享。"))));
            } else {
                panel = panel.child(note("无法生成二维码，请改用附近设备。", true));
            }
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Mode, Role, View, invitation, primary, render};
    fn setup() -> View {
        let mut v = View {
            identity: "host".into(),
            port: 47800,
            pairing_loaded: true,
            name: "办公 & A?+/#".into(),
            addresses: vec![
                [169, 254, 5, 3].into(),
                [127, 0, 0, 1].into(),
                [8, 8, 8, 8].into(),
                [192, 168, 1, 2].into(),
                [192, 168, 1, 2].into(),
            ],
            ..Default::default()
        };
        Arc::make_mut(&mut v.settings).multi_device = true;
        v
    }
    #[test]
    fn address_link_has_only_public_discovery_fields_and_a_quiet_zone() {
        let mut v = setup();
        let url = primary(&v).unwrap().url().unwrap();
        assert_eq!(
            url,
            "twindesk://pair?id=host&n=%E5%8A%9E%E5%85%AC%20%26%20A%3F%2B%2F%23&a=192.168.1.2,169.254.5.3&p=47800"
        );
        let (png, side) = render(&url).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(png))
            .read_info()
            .unwrap();
        let mut gray = vec![0; side * side];
        let info = reader.next_frame(&mut gray).unwrap();
        assert_eq!((info.width as usize, info.height as usize), (side, side));
        let qr = qrcode::QrCode::new(url.as_bytes()).unwrap();
        let scale = side / (qr.width() + 8);
        for (i, value) in gray.iter().enumerate() {
            let x = i % side / scale;
            let y = i / side / scale;
            let inside = 4..qr.width() + 4;
            let black = inside.contains(&x)
                && inside.contains(&y)
                && qr[(x - 4, y - 4)] == qrcode::Color::Dark;
            assert_eq!(*value, if black { 0 } else { 255 });
        }
        v.name = "平板".repeat(35);
        v.addresses
            .extend((3..13).map(|n| std::net::Ipv4Addr::new(192, 168, 1, n)));
        let url = primary(&v).unwrap().url().unwrap();
        assert_eq!(url.matches(',').count(), 5);
        assert!(render(&url).is_some());
        v.mode = Mode::Driven;
        assert!(primary(&v).is_none());
        v.mode = Mode::Home;
        Arc::make_mut(&mut v.settings).direct_only = true;
        assert!(primary(&v).is_none());
    }

    #[test]
    fn each_invite_uses_its_own_listener_and_cannot_fall_back_to_primary() {
        let mut v = setup();
        v.phone.active = true;
        assert!(primary(&v).is_none() && invitation(&v, None).is_none());
        v.phone.pairing_address = Some(("phone".into(), "Phone".into(), 42345));
        let phone = invitation(&v, None).unwrap();
        assert!(phone.role == Role::Phone && phone.url().unwrap().ends_with("&p=42345"));
        v.phone.code = Some(("name".into(), "123456".into()));
        assert!(invitation(&v, None).is_none());
        v.phone = Default::default();
        v.peer = Some("PC".into());
        v.tablet_active = true;
        let mut t = View {
            tablet: true,
            identity: "tablet".into(),
            port: 42500,
            ..Default::default()
        };
        let invite = invitation(&v, Some(&t)).unwrap();
        assert!(invite.role == Role::Tablet && invite.url().unwrap().contains("id=tablet&"));
        v.phone.active = true;
        v.phone.peer = Some("Phone".into());
        assert!(invitation(&v, Some(&t)).unwrap().role == Role::Tablet);
        v.phone.peer = None;
        v.phone.pairing_address = Some(("phone".into(), "Phone".into(), 42345));
        assert!(invitation(&v, Some(&t)).is_none());
        v.tablet_connected = true;
        assert!(invitation(&v, Some(&t)).unwrap().role == Role::Phone);
        v.phone = Default::default();
        v.tablet_connected = false;
        t.tablet_usb = true;
        assert!(invitation(&v, Some(&t)).is_none());
        v.presentation_until = Some(super::Instant::now());
        assert!(invitation(&v, None).is_none());
    }
}
