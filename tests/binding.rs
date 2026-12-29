use folder_meter::binding::*;
use std::time::Duration;
fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Bounds {
    Bounds {
        left,
        top,
        right,
        bottom,
    }
}
fn fixture() -> (Shell, Layout) {
    let s = Shell {
        view: 3,
        bounds: rect(-200, -20, 0, 100),
        columns: 2,
        size_column: 1,
        origins: [(-190, 4), (-190, 24), (-190, 44)],
    };
    let mut l = Layout {
        headers: vec![
            Header {
                rect: rect(-100, -20, 0, 0),
                size_label: true,
            },
            Header {
                rect: rect(-200, -20, -100, 0),
                size_label: false,
            },
        ],
        rows: vec![],
    };
    for (name, y) in NAMES.into_iter().zip([0, 20, 40]) {
        l.rows.push(Row {
            name: name.into(),
            rect: rect(-200, y, 0, y + 20),
            sizes: vec![(rect(-99, y, -2, y + 20), true)],
        });
    }
    (s, l)
}
#[test]
fn different_api_order_and_negative_monitor_coordinates() {
    let (s, mut l) = fixture();
    l.rows.reverse();
    let cells = bind(&s, &l).unwrap();
    assert_eq!(cells.map(|r| r.top), [0, 20, 40]);
}
#[test]
fn wrong_object_at_same_name_or_position() {
    let (mut s, mut l) = fixture();
    s.origins.swap(0, 1);
    assert!(bind(&s, &l).is_err());
    s.origins.swap(0, 1);
    l.rows[1].name = NAMES[0].into();
    assert!(bind(&s, &l).is_err());
    l.rows.pop();
    assert!(bind(&s, &l).is_err());
}
#[test]
fn column_moved_or_duplicated() {
    let (mut s, mut l) = fixture();
    s.size_column = 0;
    assert!(bind(&s, &l).is_err());
    s.size_column = 1;
    l.headers[1].size_label = true;
    assert!(bind(&s, &l).is_err());
    l.headers[1].size_label = false;
    l.headers[0].rect.left -= 1;
    assert!(bind(&s, &l).is_err());
}
#[test]
fn no_blank_cell_proof_no_result() {
    let (s, mut l) = fixture();
    let c = l.rows[0].sizes[0];
    for sizes in [
        vec![],
        vec![c, c],
        vec![(c.0, false)],
        vec![(rect(-120, 0, -1, 20), true)],
        vec![(rect(-80, 10, -10, 21), true)],
    ] {
        l.rows[0].sizes = sizes;
        assert!(bind(&s, &l).is_err());
    }
}
#[test]
fn clipped_or_overlapping() {
    let (s, mut l) = fixture();
    l.rows[1].rect.top = 19;
    assert!(bind(&s, &l).is_err());
    l.rows[1].rect.top = 20;
    l.rows[0].rect.left = -201;
    assert!(bind(&s, &l).is_err());
}
#[test]
fn navigation_reflow_and_deadline() {
    let (s, l) = fixture();
    assert!(confirm(&s, &s, &l, &l, MAX_AGE - Duration::from_millis(1)).is_ok());
    assert!(confirm(&s, &s, &l, &l, MAX_AGE).is_err());
    let mut changed = s.clone();
    changed.view += 1;
    assert!(confirm(&s, &changed, &l, &l, Duration::ZERO).is_err());
    let mut other = l.clone();
    other.rows[0].sizes[0].0.left += 1;
    assert!(confirm(&s, &s, &l, &other, Duration::ZERO).is_err());
}
