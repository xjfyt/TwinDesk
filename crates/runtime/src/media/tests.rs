use super::*;

fn session() -> (Session, Receiver<Value>) {
    let (tx, wire) = flume::bounded(8);
    let mut s = Session::new(tx, flume::bounded(1).0);
    s.view.local_helper = true;
    s.wire(json!({"t":"media.hello","desktop":1,"audio":true}));
    (s, wire)
}

fn listed(items: Vec<Source>) -> Sample {
    Sample::List(Some(SourceList::Legacy(items)))
}

#[test]
fn local_driver_status_is_separate_from_sources_and_never_sent_to_the_peer() {
    let (mut s, wire) = session();
    let list = serde_json::from_value(json!({
        "mtt": "disabled", "sources": []
    }))
    .unwrap();
    s.sample(Sample::List(Some(list)));
    assert_eq!(s.view.display_status, Some(DisplayStatus::Disabled));
    assert_eq!(s.view.sources.len(), defaults().len());
    assert!(wire.is_empty());
    let old = serde_json::from_str("[]").unwrap();
    s.sample(Sample::List(Some(old)));
    assert_eq!(s.view.display_status, None);
    assert!(wire.is_empty());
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
    s.sample(listed(vec![source.clone()]));
    s.act(Action::Offer(source));
    let offer = wire.recv().unwrap();
    assert!(offer.get("key").is_none() && offer.get("name").is_none());
    s.channels[0].seen -= OFFER_TIMEOUT;
    s.wire(json!({"t":"media.accept","id":offer["id"]}));
    assert!(s.channels.is_empty());
    assert_eq!(wire.recv().unwrap()["t"], "media.stop");
}

#[cfg(windows)]
#[test]
fn creating_a_display_requires_an_explicit_current_local_offer() {
    let (mut s, wire) = session();
    let source = Source {
        kind: Kind::Extend,
        key: "sudovda-temporary".into(),
        name: "SudoVDA".into(),
    };
    assert!(source.requests_display());
    assert!(!source.move_target());
    s.act(Action::Offer(source.clone()));
    assert!(wire.is_empty());
    s.sample(listed(vec![source.clone()]));
    s.mode = Mode::Driven;
    s.act(Action::Offer(source.clone()));
    assert!(wire.is_empty());
    s.mode = Mode::Home;
    s.act(Action::Offer(source));
    let offer = wire.try_recv().unwrap();
    assert_eq!(offer["kind"], "extend");
    assert!(!offer.to_string().to_lowercase().contains("sudovda"));
    assert!(s.channels[0].stream.creates_display);
    assert!(s.channels[0].worker.is_none());
    s.act(Action::Stop(s.channels[0].stream.id.clone()));
    s.wire(json!({"t":"media.accept","id":offer["id"]}));
    assert!(s.channels.is_empty());
}

#[cfg(windows)]
#[test]
fn existing_extension_requires_a_current_local_selection_and_keeps_device_data_private() {
    let (mut s, wire) = session();
    let monitor = Source {
        kind: Kind::Extend,
        key: "first-device-identity".into(),
        name: "Private monitor".into(),
    };
    s.act(Action::Offer(monitor.clone()));
    assert!(wire.is_empty());
    s.sample(listed(vec![monitor.clone()]));
    let replacement = Source {
        key: "replacement-identity".into(),
        ..monitor.clone()
    };
    s.sample(listed(vec![replacement.clone()]));
    s.act(Action::Offer(monitor));
    assert!(wire.is_empty());
    s.act(Action::Offer(replacement.clone()));
    let invitation = wire.try_recv().unwrap();
    assert_eq!(invitation["kind"], "extend");
    assert!(!invitation.to_string().contains(&replacement.key));
    assert!(!invitation.to_string().contains(&replacement.name));
}

#[test]
fn move_requests_cannot_use_a_remote_window_or_replay_old_completion() {
    let (mut s, _) = session();
    let id = "123456789abcdef0123456789abcdef0";
    let display = Source {
        kind: Kind::Screen,
        key: "named-monitor".into(),
        name: "Monitor".into(),
    };
    s.sample(listed(vec![display.clone()]));
    let mut incoming = Channel::new(id.into(), Kind::Window, None);
    incoming.stream.live = true;
    s.channels.push(incoming);
    s.act(Action::MoveWindow {
        id: id.into(),
        target: display,
        temporary: true,
    });
    s.sample(Sample::Moved(Uuid::new_v4(), MoveEvent::Held));
    assert!(s.channels[0].movement.is_none());
    assert!(s.channels[0].stream.temporary_display.is_none());
    assert!(s.view.notice.is_none());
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

#[test]
fn control_reserves_queue_and_lost_credit_recovers_without_retransmission() {
    let (mut s, wire) = session();
    let mut ch = Channel::new("test".into(), Kind::Screen, Some(defaults()[0].clone()));
    ch.stream.live = true;
    s.channels.push(ch);
    s.mode = Mode::Driven;
    let sample = |n| Sample::Data("test".into(), vec![n], Instant::now());
    s.wire.try_send(json!({"t":"k.mm"})).unwrap();
    s.sample(sample(1));
    assert_eq!(wire.try_recv().unwrap()["t"], "k.mm");
    assert!(wire.is_empty());
    s.sample(sample(2));
    assert_eq!(wire.try_recv().unwrap()["seq"], 1);
    for i in 3..=20 {
        s.sample(sample(i));
    }
    assert!(wire.is_empty());
    s.channels[0].sent = Some(Instant::now() - Duration::from_millis(751));
    s.sample(sample(21));
    let resumed = wire.try_recv().unwrap();
    assert_eq!(resumed["seq"], 2);
    assert_eq!(resumed["data"], STANDARD.encode_to_string([21]));
}

#[test]
fn stale_decode_cannot_reappear_after_stop_or_reused_wire_id() {
    let (mut s, wire) = session();
    let id = "123456789abcdef0123456789abcdef0";
    let offer = json!({"t":"media.offer","kind":"screen","id":id});
    s.wire(offer.clone());
    s.act(Action::Accept(id.into(), Kind::Screen));
    let token = s.channels[0].generation;
    s.act(Action::Stop(id.into()));
    s.wire(offer);
    s.act(Action::Accept(id.into(), Kind::Screen));
    let before = wire.len();
    s.sample(Sample::Decoded(
        token,
        Some(Arc::new(Frame::new(image::RgbaImage::new(1, 1)))),
    ));
    assert!(s.view.frame.is_none() && s.channels[0].stream.live);
    assert_eq!(before, wire.len());
}

#[test]
fn adaptive_video_backs_off_quickly_and_recovers_after_three_clear_seconds() {
    let mut rate = rate::Rate::new();
    let start = Instant::now();
    rate.update(start, Quality::Auto, false, true);
    for n in 1..=10 {
        rate.sent(n, 80_000, start);
        rate.ack(n, start + Duration::from_millis(20));
    }
    let stats = rate
        .update(start + Duration::from_secs(1), Quality::Auto, false, false)
        .unwrap();
    assert_eq!(
        (stats.tier, stats.fps, stats.kbps, stats.ack_ms),
        (1, 10, 6400, Some(20))
    );
    for second in 2..=4 {
        let now = start + Duration::from_secs(second);
        rate.sent(second + 10, 10_000, now - Duration::from_millis(20));
        rate.ack(second + 10, now);
        let result = rate.update(now, Quality::Auto, false, false).unwrap();
        assert_eq!(result.tier, if second == 4 { 2 } else { 1 });
    }
    let next = start + Duration::from_secs(5);
    assert_eq!(
        rate.update(next, Quality::Auto, true, false).unwrap().tier,
        1
    );
    assert_eq!(
        rate.update(next, Quality::Saver, false, true).unwrap().tier,
        0
    );
}
