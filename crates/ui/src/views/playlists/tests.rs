use super::edit::MOVE_SETTLE;
use super::*;
use crate::rows::ROW_RETRY_DELAY;
use store::refs;

fn entries(ids: &[u64]) -> Vec<Entry> {
    let entry =
        |&id: &u64| Entry { id: EntryId(id), track: refs::local(id.cast_signed()), info: None };
    ids.iter().map(entry).collect()
}

fn order(page: &PlaylistsPage) -> Vec<u64> {
    page.current_entries().unwrap().entries.iter().map(|entry| entry.id.0).collect()
}

#[test]
fn only_failed_reads_retry() {
    let mut page = PlaylistsPage::new();
    let now = Instant::now();
    let Request::List { seq } = page.take_requests(true).remove(0) else { panic!() };
    page.listed(seq, None, now);
    assert!(page.take_requests(true).is_empty());
    let later = now + ROW_RETRY_DELAY;
    assert!(page.retry_due(later));
    let Request::List { seq } = page.take_requests(true).remove(0) else { panic!() };
    let list = Playlist { id: PlaylistId(7), name: None, kind: Kind::Favorites };
    page.listed(seq, Some(vec![(list, 1)]), later);
    let Request::Entries { seq, id } = page.take_requests(true).remove(0) else { panic!() };
    page.entries_read(seq, id, EntriesRead::Failed, later);
    assert!(!page.retry_due(later));
    assert!(page.take_requests(true).is_empty());
    let retry = later + ROW_RETRY_DELAY;
    assert!(page.retry_due(retry));
    let Request::Entries { seq, id } = page.take_requests(true).remove(0) else { panic!() };
    page.entries_read(seq, id, EntriesRead::Gone, retry);
    assert!(!page.retry_due(retry + ROW_RETRY_DELAY));
    assert!(page.take_requests(true).is_empty());
}

fn opened() -> (PlaylistsPage, u64, PlaylistId) {
    let mut page = PlaylistsPage::new();
    let list = Playlist { id: PlaylistId(7), name: Some("l".into()), kind: Kind::Normal };
    let Request::List { seq } = page.take_requests(true).remove(0) else { panic!() };
    page.listed(seq, Some(vec![(list, 3)]), Instant::now());
    let Request::Entries { seq, id } = page.take_requests(true).remove(0) else { panic!() };
    page.entries_read(
        seq,
        id,
        EntriesRead::Found(entries(&[1, 2, 3]), Total::default()),
        Instant::now(),
    );
    page.key(Action::PlaylistsSwitch, &Rows::default(), Instant::now());
    (page, seq, id)
}

#[test]
fn held_moves_make_one_write() {
    let (mut page, seq, id) = opened();
    let start = Instant::now();
    page.key(Action::MoveDown, &Rows::default(), start);
    page.key(Action::MoveDown, &Rows::default(), start);
    assert_eq!(order(&page), [2, 3, 1], "shown at once");
    page.changed();
    assert!(page.take_requests(true).iter().all(|r| matches!(r, Request::List { .. })));
    assert_eq!(page.settle(Some(start)), None, "keys not yet at rest");
    let write = page.settle(Some(start + MOVE_SETTLE));
    assert_eq!(write, Some(Command::MoveEntry { id, entry: EntryId(1), to: 2 }));
    page.edit_started(id);
    page.entries_read(seq, id, EntriesRead::Found(entries(&[1, 2, 3]), Total::default()), start);
    assert_eq!(order(&page), [2, 3, 1]);
    assert!(page.take_requests(true).is_empty());
    page.edit_finished(id);
    assert!(matches!(page.take_requests(true)[..], [Request::Entries { .. }]), "read again");
}

#[test]
fn a_moved_entry_scrolls_before_the_edge() {
    let (mut page, seq, id) = opened();
    let now = Instant::now();
    let ids: Vec<u64> = (1..=20).collect();
    page.entries_read(seq, id, EntriesRead::Found(entries(&ids), Total::default()), now);
    assert_eq!(page.entries.window(20, 8), 0..8);
    for _ in 0..5 {
        page.key(Action::MoveDown, &Rows::default(), now);
    }
    assert_eq!(page.entries.window(20, 8), 1..9);
}

#[test]
fn removal_waits_for_fresh_entries() {
    let (mut page, _, id) = opened();
    let now = Instant::now();
    let rows = Rows::default();
    page.changed();
    let Request::Entries { seq, .. } = page.take_requests(true).pop().unwrap() else { panic!() };
    let found = |ids: &[u64]| EntriesRead::Found(entries(ids), Total::default());
    let removed = |done, expected| {
        let Done::Page(Outcome::Run(Command::RemoveEntry { entry, .. })) = done else {
            return false;
        };
        entry == EntryId(expected)
    };
    assert!(removed(page.key(Action::Delete, &rows, now), 1));
    page.edit_started(id);
    page.edit_finished(id);
    page.entries_read(seq, id, found(&[1, 2, 3]), now);
    for action in [Action::MoveDown, Action::Delete] {
        assert!(matches!(page.key(action, &rows, now), Done::Page(Outcome::Ignored)));
    }
    let Request::Entries { seq, id } = page.take_requests(true).remove(0) else { panic!() };
    page.entries_read(seq, id, found(&[2, 3]), now);
    assert!(removed(page.key(Action::Delete, &rows, now), 2));
}

#[test]
fn the_history_is_read_only_and_shows_gone_tracks_by_their_snapshot() {
    let mut page = PlaylistsPage::new();
    let list = Playlist { id: PlaylistId(7), name: None, kind: Kind::History };
    let now = Instant::now();
    let Request::List { seq } = page.take_requests(true).remove(0) else { panic!() };
    page.listed(seq, Some(vec![(list, 1)]), now);
    let Request::Entries { seq, id } = page.take_requests(true).remove(0) else { panic!() };
    let mut entries = entries(&[1]);
    let info = store::refs::TrackInfo { title: Some("T".into()), ..Default::default() };
    entries[0].info = Some(info);
    let entry = entries[0].clone();
    page.entries_read(seq, id, EntriesRead::Found(entries, Total::default()), now);

    let mut rows = Rows::default();
    let plays = |done| matches!(done, Done::Page(Outcome::Run(Command::PlayPlaylist { .. })));
    assert!(matches!(page.key(Action::RenamePlaylist, &rows, now), Done::Page(Outcome::Ignored)));
    assert!(matches!(page.key(Action::Delete, &rows, now), Done::Open(_)), "asks to clear");
    page.key(Action::PlaylistsSwitch, &rows, now);
    assert!(matches!(page.key(Action::Delete, &rows, now), Done::Page(Outcome::Ignored)));
    assert!(plays(page.key(Action::Confirm, &rows, now)));

    rows.insert(rows.generation(), vec![(entry.track.clone(), TrackRow::default())], vec![], now);
    let row = page.entry_row(&entry, &rows).unwrap();
    assert_eq!((row.info.title.as_deref(), row.mark), (Some("T"), Some(Mark::Missing)));
    for action in [Action::Confirm, Action::EntryAddTo] {
        assert!(matches!(page.key(action, &rows, now), Done::Refuse(strings::TRACK_GONE)));
    }
    let keymap = crate::views::keys::Keymap::default();
    let hints = page.row_hints(Pane::Entries, &rows, &keymap);
    assert_eq!(hints.count(), 0, "no key does anything to it");
}

/// A row looked up while no ref names the track is cached empty, and the queue would show it.
#[test]
fn a_remote_entry_shows_its_snapshot_without_a_lookup() {
    let mut page = PlaylistsPage::new();
    page.sources.insert("remote", "Remote");
    let track = provider::TrackRef { provider: "remote".into(), id: "1".into() };
    let info = store::refs::TrackInfo { title: Some("T".into()), ..Default::default() };
    let entry = Entry { id: EntryId(1), track, info: Some(info) };
    let rows = Rows::default();
    let row = page.entry_row(&entry, &rows).unwrap();
    assert_eq!((row.info.title.as_deref(), row.source), (Some("T"), Some("Remote")));
}
