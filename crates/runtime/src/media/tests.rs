use super::*;

fn session() -> (Session, Receiver<Value>) {
    let (tx, wire) = flume::bounded(8);
    let mut s = Session::new(tx, flume::bounded(1).0);
    s.view.local_helper = true;
    s.wire(json!({"t":"media.hello","desktop":1,"audio":true}));
    (s, wire)
}

fn listed(s: &mut Session, items: SourceList) {
    let token = Uuid::new_v4();
    s.begin_listing(token, false, None);
    s.sample(Sample::List(token, Some(items)));
}

#[test]
fn local_driver_status_is_separate_from_sources_and_never_sent_to_the_peer() {
    let (mut s, wire) = session();
    let list = serde_json::from_value(json!({
        "mtt": "disabled", "sources": []
    }))
    .unwrap();
    listed(&mut s, list);
    assert_eq!(s.view.display_status, Some(DisplayStatus::Disabled));
    assert_eq!(s.view.sources.len(), defaults().len());
    assert!(wire.is_empty());
    let old = serde_json::from_str("[]").unwrap();
    listed(&mut s, old);
    assert_eq!(s.view.display_status, None);
    assert!(wire.is_empty());
}

#[test]
fn delayed_listing_cannot_replace_a_new_request_after_timeout_or_cancel() {
    let (mut s, wire) = session();
    let stale = Uuid::new_v4();
    s.begin_listing(stale, false, None);
    s.list.as_mut().unwrap().started -= LIVE_TIMEOUT + Duration::from_millis(1);
    s.tick();
    assert!(!s.view.listing && matches!(s.view.notice, Some(Notice::List)));

    let mut invite = Channel::new("test".into(), Kind::Camera, None);
    invite.stream.for_app = true;
    let id = invite.stream.id.clone();
    s.channels.push(invite);
    let outputs = Uuid::new_v4();
    s.begin_listing(outputs, true, None);
    s.sample(Sample::List(
        stale,
        Some(SourceList::Windows {
            mtt: DisplayStatus::Missing,
            sources: vec![],
        }),
    ));
    assert!(s.view.listing && s.view.display_status.is_none());
    assert_eq!(s.list.as_ref().unwrap().token, outputs);
    s.act(Action::Stop(id));
    assert!(!s.view.listing && s.list.is_none());
    assert_eq!(wire.try_recv().unwrap()["id"], "test");

    let current = Uuid::new_v4();
    s.begin_listing(current, false, None);
    s.sample(Sample::Outputs(outputs, Some(vec![])));
    assert!(s.view.listing && !s.view.checked_outputs);
    s.sample(Sample::List(current, Some(SourceList::Legacy(vec![]))));
    assert!(!s.view.listing && s.list.is_none());
}

#[test]
fn remote_cannot_choose_capture_or_enable_it_by_itself() {
    let (mut s, wire) = session();
    let id = "01234567890123456789abcdefabcdef";
    s.wire(json!({"t":"media.offer","kind":"window","id":id,"key":"123-45"}));
    s.wire(json!({"t":"media.accept","id":id}));
    assert!(s.channels[0].local.is_none());
    let handle = s.channels[0].stream.id.clone();
    assert!(!s.channels[0].stream.live);
    s.mode = Mode::Driven;
    s.act(Action::Offer(defaults()[0].clone()));
    s.act(Action::Accept(handle.clone(), Kind::Window));
    assert!(!s.channels[0].stream.live && wire.is_empty());
    s.mode = Mode::Home;
    s.act(Action::Accept(handle.clone(), Kind::Camera));
    assert!(!s.channels[0].stream.live && wire.is_empty());
    s.act(Action::Accept(handle, Kind::Window));
    let accept = wire.try_recv().unwrap();
    assert_eq!(accept["t"], "media.accept");
    assert_eq!(accept["id"], id);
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
    listed(&mut s, SourceList::Legacy(vec![source.clone()]));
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
    listed(&mut s, SourceList::Legacy(vec![source.clone()]));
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
    listed(&mut s, SourceList::Legacy(vec![monitor.clone()]));
    let replacement = Source {
        key: "replacement-identity".into(),
        ..monitor.clone()
    };
    listed(&mut s, SourceList::Legacy(vec![replacement.clone()]));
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
    listed(&mut s, SourceList::Legacy(vec![display.clone()]));
    let mut incoming = Channel::new(id.into(), Kind::Window, None);
    incoming.stream.live = true;
    s.channels.push(incoming);
    s.act(Action::MoveWindow {
        id: s.channels[0].stream.id.clone(),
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
    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let mut data = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut data)
            .encode(
                &[255u8, 0, 0].repeat((w * h) as usize),
                w,
                h,
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
        data
    }
    let pixel = decode(&jpeg(8, 1), false)
        .unwrap()
        .buffer()
        .get_pixel(0, 0)
        .0;
    assert!(pixel[2] > 240 && pixel[0] < 10 && pixel[3] == 255);
    assert!(decode(&jpeg(1281, 1), false).is_none());
    assert!(decode(&jpeg(1920, 1080), true).is_some());
    assert!(decode(&jpeg(1921, 1), true).is_none());
    assert!(decode(&jpeg(1, 1081), true).is_none());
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
    s.act(Action::Accept(
        s.channels[1].stream.id.clone(),
        Kind::Camera,
    ));
    s.act(Action::Route(
        s.channels[1].stream.id.clone(),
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
    let token = s.channels[0].generation;
    let sample = |n| Sample::Data(token, vec![n], Instant::now());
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
    assert_eq!(resumed["id"], "test");
    assert_eq!(resumed["seq"], 2);
    assert_eq!(resumed["data"], STANDARD.encode_to_string([21]));
}

#[test]
fn reused_wire_id_cannot_inherit_buttons_failures_or_pictures() {
    let (mut s, wire) = session();
    let id = "123456789abcdef0123456789abcdef0";
    let offer = json!({"t":"media.offer","kind":"screen","id":id});
    s.wire(offer.clone());
    let old = s.channels[0].stream.id.clone();
    s.act(Action::Accept(old.clone(), Kind::Screen));
    let token = s.channels[0].generation;
    s.channels[0].seq = 1;
    s.channels[0].decoding.push_back(1);
    s.sample(Sample::Decoded(
        token,
        1,
        Some(Arc::new(Frame::new(image::RgbaImage::new(1, 1)))),
    ));
    assert!(s.view.frame.is_some());
    s.act(Action::Stop(old.clone()));
    assert!(s.view.frame.is_none());
    for t in ["media.accept", "media.ack", "media.stop"] {
        let msg = wire.try_recv().unwrap();
        assert_eq!(msg["t"], t);
        assert_eq!(msg["id"], id);
    }
    s.wire(offer);
    let new = s.channels[0].stream.id.clone();
    assert_ne!(old, new);
    s.act(Action::Accept(old.clone(), Kind::Screen));
    assert!(!s.channels[0].stream.live && wire.is_empty());
    s.act(Action::Accept(new, Kind::Screen));
    let before = wire.len();
    s.act(Action::Stop(old));
    s.sample(Sample::Failed(token));
    s.sample(Sample::Decoded(
        token,
        1,
        Some(Arc::new(Frame::new(image::RgbaImage::new(1, 1)))),
    ));
    assert!(s.view.frame.is_none() && s.channels[0].stream.live);
    assert_eq!(before, wire.len());
}

#[test]
fn adaptive_video_backs_off_quickly_and_recovers_after_three_clear_seconds() {
    let mut rate = rate::Rate::new();
    let start = Instant::now();
    rate.update(start, Quality::Auto, 0, true);
    for n in 1..=10 {
        rate.sent(n, 80_000, start);
        rate.ack(n, start + Duration::from_millis(20));
    }
    let stats = rate
        .update(start + Duration::from_secs(1), Quality::Auto, 0, false)
        .unwrap();
    assert_eq!(
        (stats.tier, stats.fps, stats.kbps, stats.ack_ms),
        (1, 10, 6400, Some(20))
    );
    for second in 2..=4 {
        let now = start + Duration::from_secs(second);
        rate.sent(second + 10, 10_000, now - Duration::from_millis(20));
        rate.ack(second + 10, now);
        let result = rate.update(now, Quality::Auto, 0, false).unwrap();
        assert_eq!(result.tier, if second == 4 { 2 } else { 1 });
    }
    let next = start + Duration::from_secs(5);
    assert_eq!(rate.update(next, Quality::Auto, 1, false).unwrap().tier, 1);
    assert_eq!(rate.update(next, Quality::Saver, 0, true).unwrap().tier, 0);
}

#[test]
fn stop_reaches_peer_after_queue_drains() {
    let (mut s, _) = session();
    let (tx, wire) = flume::bounded(64);
    s.wire = tx;
    let id = "123456789abcdef0123456789abcdef0";
    s.wire(json!({"t":"media.offer","kind":"screen","id":id}));
    let handle = s.channels[0].stream.id.clone();
    s.act(Action::Accept(handle.clone(), Kind::Screen));
    assert_eq!(wire.try_recv().unwrap()["t"], "media.accept");
    while !s.wire.is_full() {
        s.wire.try_send(json!({"t":"file.chunk"})).unwrap();
    }
    s.act(Action::Stop(handle));
    assert!(s.channels.is_empty());
    // A reused id cannot inherit a pending stop.
    s.wire(json!({"t":"media.offer","kind":"screen","id":id}));
    assert!(s.channels.is_empty());
    let mut sent: Vec<_> = wire.drain().collect();
    s.tick();
    sent.extend(wire.drain());
    assert!(sent.iter().any(|m| m["t"] == "media.stop" && m["id"] == id));
}

#[test]
fn ack_tracks_decoded_frame() {
    let (mut s, wire) = session();
    s.view.peer_profiles = true;
    let id = "123456789abcdef0123456789abcdef0";
    s.wire(json!({"t":"media.offer","kind":"screen","id":id}));
    s.act(Action::Accept(
        s.channels[0].stream.id.clone(),
        Kind::Screen,
    ));
    assert_eq!(wire.try_recv().unwrap()["t"], "media.accept");
    // Simulate the decoder taking frame 1 and waiting while frame 2 arrives.
    let (tx, jobs) = flume::bounded(1);
    s.channels[0].decoder = Some(tx);
    let token = s.channels[0].generation;
    let frame = |seq| json!({"t":"media.frame","id":id,"seq":seq,"data":"AQ=="});
    s.wire(frame(1));
    assert_eq!(jobs.try_recv().unwrap(), (1, vec![1u8]));
    s.channels[0].last_frame = Some(Instant::now() - Duration::from_millis(100));
    s.wire(frame(2));
    assert_eq!(jobs.len(), 1);
    assert!(wire.is_empty());
    s.sample(Sample::Decoded(
        token,
        1,
        Some(Arc::new(Frame::new(image::RgbaImage::new(1, 1)))),
    ));
    let ack = wire.try_recv().unwrap();
    assert_eq!(ack["t"], "media.ack");
    assert_eq!(ack["seq"], 1);
    // A dropped third frame and a heartbeat cannot acknowledge frame 2.
    s.channels[0].last_frame = Some(Instant::now());
    s.wire(frame(3));
    assert_eq!(wire.try_recv().unwrap()["seq"], 1);
    s.channels[0].heartbeat -= Duration::from_secs(3);
    s.tick();
    assert_eq!(wire.try_recv().unwrap()["seq"], 1);
    s.sample(Sample::Decoded(
        token,
        2,
        Some(Arc::new(Frame::new(image::RgbaImage::new(1, 1)))),
    ));
    let final_ack = wire.try_recv().unwrap();
    assert_eq!(final_ack["seq"], 3);
    assert_eq!(final_ack["videoDecoded"], 2);
}

#[test]
fn extended_profiles_require_peer_support_and_a_display_source() {
    let (mut legacy, _wire) = session();
    legacy.act(Action::Quality(Quality::FullHd));
    assert_eq!(legacy.view.quality, Quality::Auto);
    legacy.wire(json!({"t":"media.hello","desktop":1,"videoProfiles":1}));
    assert!(!legacy.view.peer_profiles);

    let (tx, _output) = flume::bounded(8);
    let mut s = Session::new(tx, flume::bounded(1).0);
    s.view.local_helper = true;
    s.wire(json!({"t":"media.hello","desktop":1,"videoProfiles":1}));
    s.act(Action::Quality(Quality::FullHd));
    assert_eq!(s.view.quality, Quality::FullHd);
    for (kind, tier) in [(Kind::Screen, 3), (Kind::Camera, 2)] {
        let source = defaults().into_iter().find(|src| src.kind == kind).unwrap();
        s.act(Action::Offer(source));
        let mut c = s.channels.pop().unwrap();
        c.stream.live = true;
        c.adjust_video(s.view.quality, 0, true);
        assert_eq!(c.stream.video.unwrap().tier, tier);
    }
}

#[test]
fn extended_profiles_adapt_to_receiver_pressure_and_remote_control() {
    let mut rate = rate::Rate::new();
    let start = Instant::now();
    let full = rate.update(start, Quality::FullHd, 0, true).unwrap();
    assert_eq!(full.target(), "1080p · 10 fps");
    rate.peer_skips(2);
    rate.peer_skips(2);
    let next = start + Duration::from_secs(1);
    let stats = rate.update(next, Quality::FullHd, 0, false).unwrap();
    assert_eq!((stats.tier, stats.dropped), (2, 2));
    assert_eq!(rate.update(next, Quality::Smooth, 0, true).unwrap().tier, 4);
    let stats = rate
        .update(next + Duration::from_secs(1), Quality::Smooth, 1, false)
        .unwrap();
    assert_eq!((stats.tier, stats.dropped), (1, 0));
}

#[test]
fn skipped_video_is_reported_without_advancing_an_unfinished_ack() {
    let (mut s, wire) = session();
    s.view.peer_profiles = true;
    let id = "123456789abcdef0123456789abcdef0";
    s.wire(json!({"t":"media.offer","kind":"screen","id":id}));
    s.act(Action::Accept(
        s.channels[0].stream.id.clone(),
        Kind::Screen,
    ));
    assert_eq!(wire.try_recv().unwrap()["t"], "media.accept");
    let c = &mut s.channels[0];
    c.seq = 1;
    c.decoding.push_back(1);
    c.last_frame = Some(Instant::now());
    s.wire(json!({"t":"media.frame","id":id,"seq":2,"data":"AQ=="}));
    let ack = wire.try_recv().unwrap();
    assert_eq!(ack["seq"], 0);
    assert_eq!(ack["videoSkips"], 1);
    let stats = s.channels[0]
        .rate
        .playback(Instant::now() + Duration::from_secs(1))
        .unwrap();
    assert_eq!((stats.fps, stats.dropped), (0, 1));
}

#[test]
fn ima_stereo_blocks_are_independent_bounded_and_match_reference() {
    let mut pcm = Vec::new();
    for n in 0..960 {
        for frequency in [0.03, 0.091] {
            let sample = ((n as f64 * frequency).sin() * 20_000.0) as i16;
            pcm.extend(sample.to_le_bytes());
        }
    }
    let packed = ima::encode(&pcm).unwrap();
    assert_eq!(packed.len(), 968);
    let output = ima::decode(&packed).unwrap();
    assert_eq!(output.len(), BLOCK);
    // First 10 stereo frames verified independently with FFmpeg's IMA WAV decoder.
    let reference: [i16; 20] = [
        0, 0, 575, 1642, 1247, 3562, 1880, 5369, 2455, 7011, 2977, 8931, 3589, 10222, 4164, 11864,
        4686, 13356, 5298, 14714,
    ];
    assert_eq!(
        &output[..40],
        reference.map(i16::to_le_bytes).as_flattened()
    );
    assert!(ima::encode(&pcm[1..]).is_none());
    assert!(ima::decode(&packed[1..]).is_none());
    for (position, value) in [(2, 89), (6, 255), (3, 1), (7, 1), (963, 16), (967, 16)] {
        let mut bad = packed;
        bad[position] = value;
        assert!(ima::decode(&bad).is_none());
    }
    let silence = vec![0; BLOCK];
    assert_eq!(
        ima::decode(&ima::encode(&silence).unwrap()).unwrap(),
        silence
    );
}

#[test]
fn audio_needs_negotiation_and_can_switch_without_a_new_invitation() {
    let (mut old, legacy_wire) = session();
    old.act(Action::Audio(AudioCodec::Ima));
    assert_eq!(old.view.audio_codec, AudioCodec::Pcm);
    let (tx, wire) = flume::bounded(8);
    let mut s = Session::new(tx, flume::bounded(1).0);
    s.view.local_helper = true;
    s.wire(json!({"t":"media.hello","desktop":1,"audio":true,"imaAdpcm":1}));
    s.act(Action::Offer(
        defaults()
            .into_iter()
            .find(|src| src.kind == Kind::Mic)
            .unwrap(),
    ));
    assert_eq!(wire.try_recv().unwrap()["t"], "media.offer");
    s.channels[0].start(); // simulated user approval and helper startup
    let token = s.channels[0].generation;
    for codec in [AudioCodec::Pcm, AudioCodec::Ima, AudioCodec::Pcm] {
        s.act(Action::Audio(codec));
        s.sample(Sample::Data(token, vec![0; BLOCK], Instant::now()));
        let mut msg = wire.try_recv().unwrap();
        assert_eq!(msg["t"], "media.audio");
        if codec == AudioCodec::Ima {
            assert_eq!(msg["audioCodec"], "ima1");
            let mut incoming =
                Channel::new(msg["id"].as_str().unwrap().to_owned(), Kind::Mic, None);
            incoming.start();
            old.channels.push(incoming);
            old.wire(msg.clone());
            assert!(old.channels.is_empty() && matches!(old.view.notice, Some(Notice::Invalid)));
            assert_eq!(legacy_wire.try_recv().unwrap()["t"], "media.stop");
        } else {
            assert!(msg.get("audioCodec").is_none());
        }
        let (actual, pcm) = AudioCodec::decode(&mut msg, true).unwrap();
        assert_eq!(actual, codec);
        assert_eq!(pcm, vec![0; BLOCK]);
    }
    let mut bad = json!({"audioCodec":"ima1","data":STANDARD.encode_to_string([0u8; BLOCK])});
    assert!(AudioCodec::decode(&mut bad, true).is_none());
    let mut unknown = json!({"audioCodec":"other","data":STANDARD.encode_to_string([0u8; BLOCK])});
    assert!(AudioCodec::decode(&mut unknown, true).is_none());
}

#[test]
fn audio_statistics_exclude_discarded_blocks_from_savings() {
    let now = Instant::now();
    let mut meter = audio::Meter::new(now);
    for _ in 0..50 {
        meter.record(AudioCodec::Ima);
    }
    meter.skip();
    let stats = meter.update(now + Duration::from_secs(1)).unwrap();
    assert_eq!(
        (stats.kbps, stats.saved_percent, stats.skipped),
        (387, 75, 1)
    );
    for _ in 0..50 {
        meter.record(AudioCodec::Pcm);
    }
    let stats = meter.update(now + Duration::from_secs(2)).unwrap();
    assert_eq!(
        (stats.kbps, stats.saved_percent, stats.skipped),
        (1536, 0, 0)
    );
}

#[test]
fn confirmed_still_screen_keeps_heartbeats_and_resumes_on_change() {
    // Fixed input: 600 identical samples at nominal 10 fps over [0, 60 s).
    // Simulate elapsed time without sleeping, count only image payload.
    for reports_decode in [false, true] {
        let (mut s, wire) = session();
        let id = "123456789abcdef0123456789abcdef0";
        let mut c = Channel::new(id.into(), Kind::Screen, Some(defaults()[0].clone()));
        c.profiles = true;
        c.start();
        let token = c.generation;
        s.channels.push(c);
        let mut last = 0;
        let mut bytes = 0;
        for n in 0..600 {
            if n > 0 {
                s.channels[0].last_frame =
                    Some(Instant::now() - Duration::from_millis((n - last) * 100));
            }
            s.sample(Sample::Data(token, vec![7; 80_000], Instant::now()));
            if let Ok(message) = wire.try_recv() {
                assert_eq!(message["t"], "media.frame");
                bytes += STANDARD
                    .decode_to_vec(message["data"].as_str().unwrap())
                    .unwrap()
                    .len();
                let mut ack = json!({"t":"media.ack","id":id,"seq":message["seq"]});
                if reports_decode {
                    ack["videoDecoded"] = message["seq"].clone();
                }
                s.wire(ack);
                last = n;
            }
        }
        assert_eq!(bytes, if reports_decode { 80_000 } else { 2_400_000 });
        let now = Instant::now() + Duration::from_secs(1);
        let stats = s.channels[0]
            .rate
            .update(now, Quality::Auto, 0, false)
            .unwrap();
        assert_eq!(stats.repeated, if reports_decode { 599 } else { 0 });
        assert_eq!(stats.dropped, 0);
        s.channels[0].heartbeat -= Duration::from_secs(2);
        s.tick();
        assert_eq!(wire.try_recv().unwrap()["t"], "media.ack");
        let mut changed = vec![7; 80_000];
        changed[79_999] = 8;
        s.sample(Sample::Data(token, changed, Instant::now()));
        assert_eq!(wire.try_recv().unwrap()["t"], "media.frame");
    }
}

#[test]
fn skipped_or_invalid_decode_feedback_does_not_suppress_new_samples() {
    let (mut s, wire) = session();
    let id = "123456789abcdef0123456789abcdef0";
    let mut c = Channel::new(id.into(), Kind::Window, Some(defaults()[0].clone()));
    c.profiles = true;
    c.start();
    let token = c.generation;
    s.channels.push(c);
    let sample = || Sample::Data(token, vec![1, 2, 3], Instant::now());
    s.sample(sample());
    assert_eq!(wire.try_recv().unwrap()["seq"], 1);
    s.wire(json!({"t":"media.ack","id":id,"seq":0,"videoDecoded":1}));
    assert_eq!(s.channels[0].decoded, None);
    s.wire(json!({"t":"media.ack","id":id,"seq":1,"videoDecoded":0}));
    s.channels[0].last_frame = Some(Instant::now() - Duration::from_millis(101));
    s.sample(sample());
    assert_eq!(wire.try_recv().unwrap()["seq"], 2);
}

#[test]
fn slow_ack_only_affects_one_still_interval() {
    let mut rate = rate::Rate::new();
    let start = Instant::now();
    rate.sent(1, 50_000, start);
    rate.ack(1, start + Duration::from_millis(200));
    for n in 1..=3 {
        let now = start + Duration::from_secs(n);
        let stats = rate.update(now, Quality::Auto, 0, false).unwrap();
        assert_eq!(stats.tier, 1);
        assert_eq!(stats.ack_ms, (n == 1).then_some(200));
    }
}

#[test]
fn stable_video_stats_do_not_wake_the_ui() {
    let mut stream = Channel::new("test".into(), Kind::Screen, Some(defaults()[0].clone()));
    stream.start();
    assert!(stream.adjust_video(Quality::Detail, 0, true));
    assert!(!stream.adjust_video(Quality::Detail, 0, true));
    assert!(stream.adjust_video(Quality::Saver, 0, true));
}

#[test]
fn weak_link_caps_manual_detail_and_yields_to_clipboard_even_before_next_report() {
    let (mut s, wire) = session();
    let id = "123456789abcdef0123456789abcdef0";
    let mut c = Channel::new(id.into(), Kind::Screen, Some(defaults()[0].clone()));
    c.start();
    let token = c.generation;
    s.channels.push(c);
    s.act(Action::Quality(Quality::Detail));
    assert_eq!(s.channels[0].stream.video.unwrap().tier, 2);
    s.set_pressure(1);
    s.tick();
    assert_eq!(s.channels[0].stream.video.unwrap().tier, 1);
    s.wire(json!({"t":"media.ack","id":id,"seq":0,"mediaPressure":2}));
    s.tick();
    assert_eq!(s.channels[0].stream.video.unwrap().tier, 0);
    s.act(Action::Quality(Quality::Detail));
    assert_eq!(s.channels[0].stream.video.unwrap().tier, 0);
    s.wire.try_send(json!({"t":"clip.image.part"})).unwrap();
    s.sample(Sample::Data(token, vec![1], Instant::now()));
    assert_eq!(wire.try_recv().unwrap()["t"], "clip.image.part");
    assert!(wire.is_empty());
    s.sample(Sample::Data(
        token,
        vec![2],
        Instant::now() - Duration::from_millis(70),
    ));
    assert!(wire.is_empty());
    s.sample(Sample::Data(token, vec![3], Instant::now()));
    assert_eq!(wire.try_recv().unwrap()["seq"], 1);
    s.sample(Sample::Data(token, vec![4], Instant::now()));
    assert!(wire.is_empty());
    s.wire(json!({"t":"media.ack","id":id,"seq":1,"mediaPressure":255}));
    s.tick();
    assert_eq!(s.channels[0].stream.pressure, 1);
    assert_eq!(s.channels[0].stream.video.unwrap().tier, 0);
}

#[test]
fn receive_pressure_is_local_and_never_advances_an_unfinished_decode() {
    let (mut s, wire) = session();
    let id = "123456789abcdef0123456789abcdef0";
    s.set_pressure(1);
    s.wire(json!({"t":"media.offer","id":id,"kind":"window"}));
    s.act(Action::Accept(
        s.channels[0].stream.id.clone(),
        Kind::Window,
    ));
    assert_eq!(wire.try_recv().unwrap()["mediaPressure"], 1);
    s.channels[0].seq = 2;
    s.channels[0].decoding.push_back(2);
    s.set_pressure(2);
    let ack = wire.try_recv().unwrap();
    assert_eq!(ack["seq"], 1);
    assert_eq!(ack["mediaPressure"], 2);
    s.set_pressure(0);
    let ack = wire.try_recv().unwrap();
    assert_eq!(ack["seq"], 1);
    assert!(ack.get("mediaPressure").is_none());
}

#[test]
fn confirmed_still_image_recovers_gradually_after_pressure() {
    let mut rate = rate::Rate::new();
    let start = Instant::now();
    let q = Quality::FullHd;
    assert_eq!(rate.update(start, q, 2, true).unwrap().tier, 0);
    for sec in 1..=3 {
        let now = start + Duration::from_secs(sec);
        assert_eq!(rate.update(now, q, 0, false).unwrap().tier, 0);
    }
    rate.confirm_picture();
    for sec in 1..=9 {
        let now = start + Duration::from_secs(3 + sec);
        assert_eq!(rate.update(now, q, 0, false).unwrap().tier, (sec / 3) as u8);
    }
}

#[test]
fn presentation_declines_new_offers_without_revoking_old_ones() {
    let (mut s, wire) = session();
    let first = "123456789abcdef0123456789abcdef0";
    let second = "123456789abcdef0123456789abcdef1";
    s.wire(json!({"t":"media.offer","id":first,"kind":"window"}));
    s.presentation = true;
    let offer = json!({"t":"media.offer","id":second,"kind":"mic"});
    s.wire(offer.clone());
    let declined = wire.try_recv().unwrap();
    assert_eq!(declined["t"], "media.stop");
    assert_eq!(declined["id"], second);
    assert_eq!(s.channels.len(), 1);
    s.act(Action::Accept(
        s.channels[0].stream.id.clone(),
        Kind::Window,
    ));
    assert_eq!(wire.try_recv().unwrap()["id"], first);
    s.presentation = false;
    s.wire(offer);
    assert_eq!(s.channels.len(), 2);
    assert!(s.channels[0].stream.live);
}

#[test]
fn emergency_video_requires_sustained_pressure_and_recovers_one_step_at_a_time() {
    let mut rate = rate::Rate::new();
    let mut now = Instant::now();
    assert_eq!(rate.update(now, Quality::FullHd, 2, true).unwrap().tier, 0);
    for (drops, emergency) in [(2, false), (0, false), (2, false), (2, true)] {
        for _ in 0..drops {
            rate.drop_frame();
        }
        now += Duration::from_secs(1);
        let stats = rate.update(now, Quality::FullHd, 2, false).unwrap();
        assert_eq!(stats.emergency(), emergency);
    }
    assert!(rate.constrain(Quality::Auto, 0).is_none());
    for seq in 1..=6 {
        rate.sent(seq, 15000, now);
        rate.ack(seq, now + Duration::from_millis(45));
        now += Duration::from_secs(1);
        let stats = rate.update(now, Quality::Auto, 0, false).unwrap();
        assert_eq!(stats.tier, [5, 5, 0, 0, 0, 1][seq as usize - 1]);
    }
}

#[test]
fn saver_needs_two_fresh_slow_acks_to_reach_emergency() {
    let mut rate = rate::Rate::new();
    let start = Instant::now();
    rate.update(start, Quality::Saver, 0, true);
    for second in 1..=4 {
        let now = start + Duration::from_secs(second);
        if second != 2 {
            rate.sent(second, 25000, now - Duration::from_millis(310));
            rate.ack(second, now);
        }
        let stats = rate.update(now, Quality::Saver, 0, false).unwrap();
        assert_eq!(stats.emergency(), second == 4);
        if stats.emergency() {
            assert_eq!(stats.target(), "240p · 2 fps");
        }
    }
}
