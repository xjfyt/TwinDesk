use super::*;

fn session() -> (Session, Receiver<Value>) {
    let (tx, wire) = flume::bounded(8);
    let mut s = Session::new(tx, flume::bounded(1).0);
    s.view.local_helper = true;
    s.wire(json!({"t":"media.hello","desktop":1,"audio":true}));
    (s, wire)
}

#[test]
fn remote_cannot_choose_capture_or_enable_it_by_itself() {
    let (mut s, wire) = session();
    let id = "01234567890123456789abcdefabcdef";
    s.wire(json!({"t":"media.offer","kind":"window","id":id,"key":"123-45"}));
    s.wire(json!({"t":"media.accept","id":id}));
    assert!(s.channels[0].local.is_none());
    assert!(!s.channels[0].stream.live);
    s.mode = Mode::Driven;
    s.act(Action::Offer(defaults()[0].clone()));
    s.act(Action::Accept(id.into(), Kind::Window));
    assert!(!s.channels[0].stream.live && wire.is_empty());
    s.mode = Mode::Home;
    s.act(Action::Accept(id.into(), Kind::Camera));
    assert!(!s.channels[0].stream.live && wire.is_empty());
    s.act(Action::Accept(id.into(), Kind::Window));
    assert_eq!(wire.recv().unwrap()["t"], "media.accept");
    s.wire(json!({"t":"media.frame","id":id,"seq":1,"data":"!"}));
    assert!(s.view.frame.is_none() && s.channels.is_empty());
    assert_eq!(wire.recv().unwrap()["t"], "media.stop");
}

#[test]
fn stale_offer_cannot_reopen_capture_and_titles_stay_private() {
    let (mut s, wire) = session();
    let source = Source {
        kind: Kind::Window,
        key: "123-45".into(),
        name: "Confidential".into(),
    };
    s.act(Action::Offer(source.clone()));
    assert!(wire.is_empty());
    s.sample(Sample::List(Some(vec![source.clone()])));
    s.act(Action::Offer(source));
    let offer = wire.recv().unwrap();
    assert!(offer.get("key").is_none() && offer.get("name").is_none());
    s.channels[0].seen -= OFFER_TIMEOUT;
    s.wire(json!({"t":"media.accept","id":offer["id"]}));
    assert!(s.channels.is_empty());
    assert_eq!(wire.recv().unwrap()["t"], "media.stop");
}

#[test]
fn jpeg_is_bounded_and_in_gpui_channel_order() {
    fn jpeg(w: u32) -> Vec<u8> {
        let mut data = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut data)
            .encode(
                &[255u8, 0, 0].repeat(w as usize),
                w,
                1,
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
        data
    }
    let pixel = decode(&jpeg(8)).unwrap().buffer().get_pixel(0, 0).0;
    assert!(pixel[2] > 240 && pixel[0] < 10 && pixel[3] == 255);
    assert!(decode(&jpeg(1281)).is_none());
}

#[test]
fn app_invitation_requires_capability_and_local_device() {
    let (mut s, wire) = session();
    let camera = defaults()
        .into_iter()
        .find(|d| d.kind == Kind::Camera)
        .unwrap();
    s.act(Action::OfferToApp(camera.clone()));
    assert!(wire.is_empty());
    s.view.peer_camera_output = true;
    s.act(Action::OfferToApp(camera));
    let offer = wire.recv().unwrap();
    assert_eq!(offer["forApp"], true);
    s.wire(json!({"t":"media.accept","id":offer["id"]}));
    assert!(!s.channels[0].stream.live);
    let id = "123456789abcdef0123456789abcdef0";
    let mut incoming = Channel::new(id.into(), Kind::Camera, None);
    incoming.stream.for_app = true;
    s.channels.push(incoming);
    s.act(Action::Accept(id.into(), Kind::Camera));
    s.act(Action::Route(
        id.into(),
        Source {
            kind: Kind::Camera,
            key: "obs".into(),
            name: "unlisted".into(),
        },
    ));
    assert!(wire.is_empty() && !s.channels[1].stream.live);
}

#[test]
fn nv12_has_even_black_letterboxing_and_correct_chroma_order() {
    let frame = Frame::new(image::RgbaImage::from_pixel(
        3,
        3,
        image::Rgba([0, 0, 255, 255]),
    ));
    let bytes = outputs::nv12(&frame);
    let chroma = 1280 * 720;
    assert_eq!(bytes.len(), chroma * 3 / 2);
    assert_eq!(bytes[0], 16);
    assert_eq!(bytes[chroma], 128);
    assert_eq!(bytes[640], 82);
    assert_eq!(&bytes[chroma + 640..chroma + 642], &[90, 240]);
}
