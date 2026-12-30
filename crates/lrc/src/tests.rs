use super::*;

#[test]
fn times() {
    for (tag, ms) in [
        ("0:0", 0),
        ("1:59.5", 119_500),
        ("00:10,05", 10_050),
        ("02:03:005", 123_005),
        ("00001234:56.7899", 74_096_789),
        ("153722867280912:55.807", i64::MAX),
    ] {
        let timeline = parse(&format!("[{tag}]a"), None).unwrap();
        assert_eq!(timeline.groups()[0].at, ms, "{tag}");
    }
}

#[test]
fn misses_and_overflow() {
    for input in [
        "plain [0:00]text\n[ar:name]",
        "[0:00]  \n[0:01]<0:01.2>\u{9b}",
        "[0:60]a\n[+1:00]b\n[0:01.]c\n[0:01.123x]d",
        "[153722867280912:55.808]a\n[999999999999999999999:00]b",
        "[0:00]a\n[offset:-9223372036854775808]",
    ] {
        assert!(parse(input, None).is_none(), "{input}");
    }
    let timeline = parse("[0:60][0:01][153722867280912:55.807]a\n[offset:-1]", None).unwrap();
    assert_eq!(timeline.groups().len(), 1);
    assert_eq!(timeline.groups()[0].at, 1001);
}

fn strings(lines: &[Arc<str>]) -> Vec<&str> {
    lines.iter().map(AsRef::as_ref).collect()
}

#[test]
fn repeated_stamps_inline_lines_and_late_offset() {
    let timeline = parse(
        "\u{feff}[0:03] [0:01][0:01] A<0:01.5>歌<live> [0:04]\r\n\
         [offset:-100]\r[0:01] \r[0:01]B\x1b\u{85}\x7f\n[0:01]B\n\
         [0:02]\n[OfFsEt: +1500]\n[offset:bad]",
        None,
    )
    .unwrap();
    let [first, gap, last] = timeline.groups() else { panic!() };
    assert_eq!([first.at, gap.at, last.at], [-500, 500, 1500]);
    assert_eq!(strings(&first.lines), ["A歌<live>", "B"]);
    assert!(gap.lines.is_empty());
    assert!(Arc::ptr_eq(&first.lines[0], &last.lines[0]));
}

#[test]
fn translation_priority_and_order() {
    let original = "[0:01]a\n[0:01.1]\n[0:01.4]b\n[offset:100]";
    for (translation, first, last) in [
        ("[0:01.2]x\n[0:01.4]y\n[offset:100]", vec!["x"], vec!["y"]),
        ("[0:01.3]x\n[0:01.4]y", vec![], vec!["x"]),
        ("[0:01.15]x", vec![], vec!["x"]),
        ("[0:01.1]x", vec!["x"], vec![]),
        ("[0:01]x\n[0:00.8]y", vec!["y"], vec!["x"]),
        ("[0:00.4]x\n[0:01.801]y", vec!["x"], vec![]),
        ("[0:00.9]a\n[0:00.9]x\n[0:00.9]y\n[0:01.3]b", vec!["x", "y"], vec![]),
    ] {
        let timeline = parse(original, Some(translation)).unwrap();
        let [a, gap, b] = timeline.groups() else { panic!() };
        assert_eq!([a.at, gap.at, b.at], [900, 1000, 1300]);
        assert_eq!(strings(&a.translation), first, "{translation}");
        assert!(gap.translation.is_empty());
        assert_eq!(strings(&b.translation), last, "{translation}");
    }
}

#[test]
fn lookup_tracks_seeks_and_gaps() {
    let timeline = parse("[0:00]a\n[0:01]\n[0:02]b", None).unwrap();
    assert_eq!(timeline.current(None, 100), None);
    for (ms, offset, expected) in [
        (0, -1, None),
        (0, 0, Some(0)),
        (999, 1, Some(1)),
        (2000, 0, Some(2)),
        (999, 0, Some(0)),
        (u64::MAX, i64::MAX, Some(2)),
    ] {
        assert_eq!(timeline.current(Some(Duration::from_millis(ms)), offset), expected);
    }
}

#[test]
fn limits_apply_per_document_before_deduplication() {
    let mut input = "[0:00]".repeat(MAX_STAMPS);
    input.push('a');
    assert!(parse(&input, None).is_some());
    input.push_str("\n[0:01]b");
    assert!(parse(&input, None).is_none());
    let mut long = format!("[0:00]{}", "a".repeat(provider::MAX_LYRIC_DOCUMENT - 6));
    assert!(parse(&long, None).is_some());
    long.push('b');
    assert!(parse(&long, None).is_none());
    assert!(parse("[0:00]a", Some(&long)).is_some());
}

fn prefixes(t: &Timeline, ms: u64, offset: i64) -> Vec<&str> {
    let c = t.cursor(Some(Duration::from_millis(ms)), offset).unwrap();
    let g = &t.groups()[c.group];
    g.lines.iter().enumerate().map(|(i, line)| &line[..g.highlighted(i, c)]).collect()
}

#[test]
fn simultaneous_lines_advance_independently() {
    let t = parse(
        "[0:01]<0:01.2> 春<0:01.5>风<0:01.5>来<0:02>\n\
         [0:01]a<0:01.4>b<live>\n[0:01]plain\n[0:01]<0:02>x<0:01>y",
        Some("[0:01]one<0:01.4> two"),
    )
    .unwrap();
    assert_eq!(prefixes(&t, 1199, 0), ["", "a", "plain", "xy"]);
    assert_eq!(prefixes(&t, 1200, 0), ["春", "a", "plain", "xy"]);
    assert_eq!(prefixes(&t, 1500, -1), ["春", "ab<live>", "plain", "xy"]);
    assert_eq!(prefixes(&t, 1499, 1), ["春风来", "ab<live>", "plain", "xy"]);
    assert_eq!(strings(&t.groups()[0].translation), ["one two"]);
}

#[test]
fn inline_stamps_share_boundaries_and_leave_literal_brackets_intact() {
    let t = parse(
        "[0:01]春[00:01:50]风[0:02]\n\
         [0:01]<0:01.2>甲[0:01.3][0:01.5]乙<0:02>\n\
         [0:01]a[合唱][0:60][0:xx]<[0:01.5]b\n\
         [0:01]x[0:02]y<0:01.5>z",
        Some("[0:01]one[0:01.5] two[0:02]"),
    )
    .unwrap();
    assert_eq!(prefixes(&t, 1499, 0), ["春", "甲", "a[合唱][0:60][0:xx]<", "xyz"]);
    assert_eq!(prefixes(&t, 2000, 0), ["春风", "甲乙", "a[合唱][0:60][0:xx]<b", "xyz"]);
    assert_eq!(strings(&t.groups()[0].translation), ["one two"]);
}

#[test]
fn repeated_stamps_share_rhythm_but_identical_text_can_vary() {
    let t = timeline(&provider::LyricDocument {
        original: "[offset:100]\n[0:03][0:01]a[0:03.5]b\n[0:05]ab\n[0:05]a<0:05.8>b".into(),
        segment: Some(provider::Segment { start: Duration::from_millis(900), end: None }),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(prefixes(&t, 499, 0), ["a"]);
    assert_eq!(prefixes(&t, 500, 0), ["ab"]);
    assert_eq!(prefixes(&t, 2500, 0), ["ab"]);
    assert_eq!(prefixes(&t, 4500, 0), ["a"]);
    assert!(Arc::ptr_eq(&t.groups()[0].timings[0].1, &t.groups()[1].timings[0].1));
}

#[test]
fn stepping_over_gaps_uses_the_displayed_phrase_start() {
    let t = parse("[offset:200]\n[0:01]a\n[0:01]b\n[0:04]\n[0:06]c", None).unwrap();
    assert_eq!(t.neighbor(None, false), Some(0));
    assert_eq!(t.neighbor(Some(0), false), Some(2));
    assert_eq!(t.neighbor(Some(1), true), Some(0));
    assert_eq!(t.neighbor(Some(2), false), None);
    let end = Duration::from_millis(5500);
    assert_eq!(t.start(0, 300, end), Some(Duration::from_millis(500)));
    assert_eq!(t.start(0, 900, end), Some(Duration::ZERO));
    assert_eq!(t.start(0, 900, Duration::ZERO), None);
    assert_eq!(t.start(0, 3800, end), None, "a gap has already started");
    assert_eq!(t.start(2, 300, end), None);
    assert_eq!(t.current(t.start(0, -300, end), -300), Some(0));
}

#[test]
fn only_the_phrase_active_at_zero_can_seek_there() {
    let t = parse("[offset:200]\n[0:00]a\n[0:00.1]b\n[0:02]c", None).unwrap();
    let end = Duration::from_secs(3);
    assert_eq!(t.start(0, 100, end), None);
    assert_eq!(t.start(1, 100, end), Some(Duration::ZERO));
    assert_eq!(t.current(t.start(1, 100, end), 100), Some(1));
}
