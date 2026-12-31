use folder_meter::{
    Size,
    binding::NAMES,
    lab::{
        IndicatorSource, LabLevel,
        delivery::{Inbox, LIMIT, REQUEST, RESPONSE, Request},
    },
    scan::Reading,
    snapshot::{Builder, Snapshot},
};
use std::time::{Duration, Instant};

fn snapshot() -> Snapshot {
    let mut b = Builder::lab();
    b.add_file(1, 11).unwrap();
    for key in [2, 0, 1] {
        let id = b
            .enter(2, &NAMES[key].encode_utf16().collect::<Vec<_>>())
            .unwrap();
        b.add_file(id, (key + 1) as u64).unwrap();
    }
    b.finish([11, 6, 0].map(|n| Reading {
        size: Size::Complete(n),
        ..Reading::default()
    }))
    .unwrap()
}

#[test]
fn private_reply_is_one_shot_across_refresh_and_navigation() {
    let mut inbox = Inbox::new(44).unwrap();
    let now = Instant::now();
    let root = LabLevel::ROOT;
    let child = LabLevel::new(1).unwrap();
    let data = snapshot();
    let old = inbox.begin(root, now).unwrap().reply(&data).unwrap();
    let staged = inbox.stage(&old, now).unwrap().unwrap();
    let other = inbox.begin(child, now).unwrap().reply(&data).unwrap();
    let latest = inbox.begin(root, now).unwrap().reply(&data).unwrap();
    assert!(inbox.stage(&old, now).unwrap().is_none());
    assert!(inbox.stage(&other, now).unwrap().is_none());
    let current = inbox.stage(&latest, now).unwrap().unwrap();
    assert!(inbox.commit(&staged, root, now).is_err());
    assert!(inbox.stage(&latest, now).unwrap().is_none());
    assert!(IndicatorSource::Delivered(&current).bind(child).is_err());
    assert_eq!(
        IndicatorSource::Delivered(&current)
            .bind(root)
            .unwrap()
            .bytes(),
        [11, 6, 0]
    );
    inbox.commit(&current, root, now).unwrap();
    assert!(inbox.commit(&current, root, now).is_err());
    assert!(inbox.stage(&latest, now).unwrap().is_none());
    let request = inbox.begin(child, now).unwrap();
    let frame = Request::decode(&request.encode().unwrap())
        .unwrap()
        .reply(&data)
        .unwrap();
    let ready = inbox.stage(&frame, now).unwrap().unwrap();
    assert_eq!(
        IndicatorSource::Delivered(&ready)
            .bind(child)
            .unwrap()
            .bytes(),
        [1, 2, 3]
    );
    inbox.cancel();
    assert!(inbox.commit(&ready, child, now).is_err());
    assert!(inbox.stage(&frame, now).unwrap().is_none());
    assert!(
        inbox
            .begin(LabLevel::new(2).unwrap(), now)
            .unwrap()
            .reply(&data)
            .is_err()
    );
}

#[test]
fn malformed_messages_close_even_a_prepared_channel() {
    let start = Instant::now();
    let level = LabLevel::ROOT;
    assert!(Inbox::new(0).is_err());
    let request = Inbox::new(1).unwrap().begin(level, start).unwrap();
    let header = request.encode().unwrap();
    let reply = request.reply(&snapshot()).unwrap();
    let rejects = |bad: &[u8]| {
        let mut inbox = Inbox::new(1).unwrap();
        inbox.begin(level, start).unwrap();
        let staged = inbox.stage(&reply, start).unwrap().unwrap();
        assert!(inbox.stage(bad, start).is_err());
        assert!(inbox.commit(&staged, level, start).is_err());
        assert!(inbox.begin(level, start).is_err());
    };
    for n in 0..REQUEST {
        assert!(Request::decode(&header[..n]).is_err());
    }
    for n in 0..RESPONSE {
        rejects(&reply[..n]);
    }
    assert!(Request::decode(&reply).is_err());
    rejects(&[reply.as_slice(), &[0]].concat());
    rejects(&[reply.as_slice(), reply.as_slice()].concat());
    for i in 0..REQUEST {
        let mut bad = reply;
        bad[i] ^= 1;
        rejects(&bad);
    }
    for slot in 0..3 {
        let mut bad = reply;
        bad[REQUEST + slot * 16..REQUEST + (slot + 1) * 16].fill(0xff);
        rejects(&bad);
    }
}

#[test]
fn expiry_is_checked_before_draw_and_before_publication() {
    let root = LabLevel::ROOT;
    let data = snapshot();
    let start = Instant::now();
    let soon = start + LIMIT - Duration::from_nanos(1);
    let mut inbox = Inbox::new(1).unwrap();
    for bad in [start - Duration::from_millis(1), start + LIMIT] {
        let packet = inbox.begin(root, start).unwrap().reply(&data).unwrap();
        assert!(inbox.stage(&packet, bad).unwrap().is_none());
        assert!(inbox.stage(&packet, start).unwrap().is_none());
        let packet = inbox.begin(root, start).unwrap().reply(&data).unwrap();
        let staged = inbox.stage(&packet, start).unwrap().unwrap();
        assert!(inbox.commit(&staged, root, bad).is_err());
        assert!(inbox.commit(&staged, root, soon).is_err());
    }
    let packet = inbox.begin(root, start).unwrap().reply(&data).unwrap();
    let staged = inbox.stage(&packet, soon).unwrap().unwrap();
    inbox.commit(&staged, root, soon).unwrap();
    let packet = inbox.begin(root, start).unwrap().reply(&data).unwrap();
    let staged = inbox.stage(&packet, start).unwrap().unwrap();
    assert!(
        inbox
            .commit(&staged, LabLevel::new(1).unwrap(), start)
            .is_err()
    );
    assert!(inbox.commit(&staged, root, start).is_err());
}
