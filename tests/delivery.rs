use folder_meter::{
    Size,
    binding::NAMES,
    lab::{
        IndicatorSource, LabLevel,
        delivery::{Inbox, LIMIT, Prepared, REQUEST, RESPONSE, Request},
    },
    scan::Reading,
    snapshot::{Builder, Snapshot},
};
use std::time::{Duration, Instant};

fn approve(frame: &Prepared, sent: &[u8; RESPONSE]) -> [u8; RESPONSE] {
    let mut header: [u8; REQUEST] = sent[..REQUEST].try_into().unwrap();
    header[4] = 1;
    header[6..8].copy_from_slice(&(REQUEST as u16).to_le_bytes());
    Request::decode(&header)
        .unwrap()
        .approval(sent, &frame.receipt().unwrap())
        .unwrap()
}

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
    assert!(
        inbox
            .commit(&staged, &approve(&staged, &old), root, now)
            .is_err()
    );
    assert!(inbox.stage(&latest, now).unwrap().is_none());
    assert!(IndicatorSource::Delivered(&current).bind(child).is_err());
    assert_eq!(
        IndicatorSource::Delivered(&current)
            .bind(root)
            .unwrap()
            .bytes(),
        [11, 6, 0]
    );
    inbox
        .commit(&current, &approve(&current, &latest), root, now)
        .unwrap();
    assert!(
        inbox
            .commit(&current, &approve(&current, &latest), root, now)
            .is_err()
    );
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
    assert!(
        inbox
            .commit(&ready, &approve(&ready, &frame), child, now)
            .is_err()
    );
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
        assert!(
            inbox
                .commit(&staged, &approve(&staged, &reply), level, start)
                .is_err()
        );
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
        assert!(
            inbox
                .commit(&staged, &approve(&staged, &packet), root, bad)
                .is_err()
        );
        assert!(
            inbox
                .commit(&staged, &approve(&staged, &packet), root, soon)
                .is_err()
        );
    }
    let packet = inbox.begin(root, start).unwrap().reply(&data).unwrap();
    let staged = inbox.stage(&packet, soon).unwrap().unwrap();
    inbox
        .commit(&staged, &approve(&staged, &packet), root, soon)
        .unwrap();
    let packet = inbox.begin(root, start).unwrap().reply(&data).unwrap();
    let staged = inbox.stage(&packet, start).unwrap().unwrap();
    assert!(
        inbox
            .commit(
                &staged,
                &approve(&staged, &packet),
                LabLevel::new(1).unwrap(),
                start
            )
            .is_err()
    );
    assert!(
        inbox
            .commit(&staged, &approve(&staged, &packet), root, start)
            .is_err()
    );
}

#[test]
fn ready_and_approval_are_distinct_exact_frames() {
    let now = Instant::now();
    let level = LabLevel::ROOT;
    let data = snapshot();
    let setup = || {
        let mut inbox = Inbox::new(77).unwrap();
        let request = inbox.begin(level, now).unwrap();
        let sent = request.reply(&data).unwrap();
        let staged = inbox.stage(&sent, now).unwrap().unwrap();
        (inbox, request, sent, staged)
    };
    let (mut inbox, request, sent, staged) = setup();
    let ready = staged.receipt().unwrap();
    let ok = request.approval(&sent, &ready).unwrap();
    assert!(request.approval(&sent, &sent).is_err());
    assert!(request.approval(&sent, &ok).is_err());
    let other = Inbox::new(78).unwrap().begin(level, now).unwrap();
    assert!(other.approval(&sent, &ready).is_err());
    let reject = |bad: &[u8]| {
        let (mut inbox, _, _, staged) = setup();
        assert!(inbox.commit(&staged, bad, level, now).is_err());
        assert!(inbox.commit(&staged, &ok, level, now).is_err());
        assert!(inbox.begin(level, now).is_err());
    };
    reject(&sent);
    reject(&ready);
    for n in 0..RESPONSE {
        assert!(request.approval(&sent, &ready[..n]).is_err());
        reject(&ok[..n]);
        let mut wrong = ready;
        wrong[n] ^= 1;
        assert!(request.approval(&sent, &wrong).is_err());
        let mut wrong = ok;
        wrong[n] ^= 1;
        reject(&wrong);
    }
    assert!(
        request
            .approval(&sent, &[ready.as_slice(), &[0]].concat())
            .is_err()
    );
    reject(&[ok.as_slice(), &[0]].concat());
    inbox.commit(&staged, &ok, level, now).unwrap();
}

#[test]
fn conflicting_totals_revoke_pending_pixels_even_if_the_header_matches() {
    let now = Instant::now();
    let level = LabLevel::ROOT;
    let data = snapshot();
    for slot in 0..3 {
        let mut inbox = Inbox::new(88).unwrap();
        let request = inbox.begin(level, now).unwrap();
        let sent = request.reply(&data).unwrap();
        let staged = inbox.stage(&sent, now).unwrap().unwrap();
        let ok = request.approval(&sent, &staged.receipt().unwrap()).unwrap();
        let mut changed = sent;
        changed[REQUEST + slot * 16] ^= 1;
        assert!(inbox.stage(&changed, now).is_err());
        assert!(inbox.commit(&staged, &ok, level, now).is_err());
        // Accidentally reused identifiers cannot mix two different buffers.
        let mut other = Inbox::new(88).unwrap();
        other.begin(level, now).unwrap();
        let second = other.stage(&changed, now).unwrap().unwrap();
        let second_ok = request
            .approval(&changed, &second.receipt().unwrap())
            .unwrap();
        assert!(other.commit(&staged, &second_ok, level, now).is_err());
    }
}

#[test]
fn approval_cannot_predate_measurement_or_survive_navigation() {
    let start = Instant::now();
    let later = start + Duration::from_millis(100);
    let level = LabLevel::ROOT;
    let data = snapshot();
    let mut inbox = Inbox::new(99).unwrap();
    let request = inbox.begin(level, start).unwrap();
    let sent = request.reply(&data).unwrap();
    let old = inbox.stage(&sent, later).unwrap().unwrap();
    let grant = request.approval(&sent, &old.receipt().unwrap()).unwrap();
    assert!(inbox.commit(&old, &grant, level, start).is_err());
    assert!(inbox.commit(&old, &grant, level, later).is_err());
    let request = inbox.begin(level, later).unwrap();
    let sent = request.reply(&data).unwrap();
    let new = inbox.stage(&sent, later).unwrap().unwrap();
    assert!(inbox.commit(&new, &grant, level, later).is_err());
}
