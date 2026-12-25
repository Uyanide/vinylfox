//! Playback state kept across a restart: saved, torn down and restored on the same store.

mod common;

use std::time::Duration;

use common::*;
use playback::player::{Notice, Player};
use playback::session::Session;
use playback::state::{self, Source};
use provider::TrackRef;
use queue::{EntryId, Repeat};
use store::filter::FilterSet;
use store::playlists::{self, Entry, PlaylistId};

fn library() -> Library {
    Library::new(
        &[
            ("1.flac", engine_fixture("sine-a.flac")),
            ("2.flac", engine_fixture("sine-b.flac")),
            ("3.flac", engine_fixture("sine.flac")),
            ("4.flac", app_fixture("flac16.flac")),
            ("img.flac", engine_fixture("sine.flac")),
        ],
        &[],
    )
}

fn tracks(library: &Library, names: &[&str]) -> Vec<TrackRef> {
    let pairs: Vec<(&str, u32)> = names.iter().map(|name| (*name, 0)).collect();
    library.entries(&pairs).into_iter().map(|entry| entry.track).collect()
}

fn snapshot(tracks: Vec<TrackRef>) -> Vec<Entry> {
    (1..).zip(tracks).map(|(n, track)| Entry { id: EntryId(n), track, info: None }).collect()
}

/// Name of the list `playlist` makes.
const NAME: &str = "list";

fn playlist(library: &Library, names: &[&str]) -> PlaylistId {
    let tracks: Vec<_> = tracks(library, names).into_iter().map(|track| (track, None)).collect();
    library
        .store()
        .call(move |conn| {
            let id = playlists::create(conn, NAME, None)?;
            playlists::add(conn, id, &tracks)?;
            anyhow::Ok(id)
        })
        .unwrap()
        .unwrap()
}

/// A session restored from the library's store, as at startup.
fn session(library: &Library) -> Rig<Session> {
    let store = library.store();
    Rig::new(library).map(|player| Session::restore(player, store).unwrap())
}

/// Saves as at quit and stops the engine.
fn quit(rig: Rig<Session>) {
    drop(rig.map(Session::shutdown));
}

fn player(rig: &Rig<Session>) -> &Player {
    rig.player.player()
}

fn assert_near(at: Option<Duration>, expected: Duration) {
    let at = at.expect("a position");
    assert!(at.abs_diff(expected) < Duration::from_millis(1), "at {at:?}, expected {expected:?}");
}

#[test]
fn restart_restores_paused_with_everything_in_place() {
    let library = library();
    let id = playlist(&library, &["1.flac", "2.flac", "3.flac"]);
    let pushed = tracks(&library, &["4.flac"]).remove(0);
    let mut rig = session(&library);
    rig.player.play_playlist(id, None).unwrap();
    rig.player.set_shuffle(true);
    rig.player.set_repeat(Repeat::All);
    rig.player.set_volume(0.4);
    rig.player.push_next(pushed.clone(), None);
    rig.render(4410);
    rig.player.pause();
    let position = player(&rig).position().unwrap();
    let saved = player(&rig).queue().state();
    quit(rig);

    let mut rig = session(&library);
    rig.render(CHUNK);
    assert!(player(&rig).engine().unwrap().is_paused());
    assert!(rig.audio.iter().all(|&sample| sample == 0.0), "nothing heard while paused");
    assert_near(player(&rig).position(), position);
    assert_eq!(player(&rig).queue().state(), saved);
    assert_eq!(rig.player.volume(), 0.4);
    assert_eq!(rig.player.source(), Some(&Source::Playlist { id, name: Some(NAME.into()) }));

    rig.player.edit_playlist(id, move |conn| playlists::add(conn, id, &[(pushed, None)])).unwrap();
    assert_eq!(player(&rig).queue().state().entries.len(), 4, "edits reach the queue");
}

#[test]
fn seek_during_relink_survives_a_due_tick() {
    let library = library();
    let mut rig = session(&library);
    rig.player.play_snapshot(snapshot(tracks(&library, &["3.flac", "2.flac"])), None);
    rig.render(CHUNK);
    let to = Duration::from_millis(100);
    rig.player.begin_relink();
    rig.player.seek(to);
    rig.player.tick(std::time::Instant::now() + Duration::from_secs(60));
    rig.player.finish_relink(None);
    let saved = || library.store().call(|db| state::load(db)).unwrap().unwrap().position;
    assert_eq!(saved(), to);
    rig.player.begin_relink();
    rig.player.seek(to);
    rig.player.next();
    rig.player.finish_relink(None);
    assert_eq!(saved(), Duration::ZERO);
}

#[test]
fn seek_before_a_restored_track_starts_moves_its_start() {
    let library = library();
    let mut rig = session(&library);
    rig.player.play_snapshot(snapshot(tracks(&library, &["3.flac"])), None);
    rig.render(8820);
    rig.player.pause();
    let saved = player(&rig).position().unwrap();
    quit(rig);

    let mut rig = session(&library);
    let to = Duration::from_millis(50);
    rig.player.seek(to);
    rig.render(CHUNK);
    assert_near(player(&rig).position(), to);
    rig.player.play();
    rig.render(CHUNK);
    assert!(player(&rig).position().unwrap() < saved, "the engine went to the seek target");
}

#[test]
fn track_held_only_by_the_queue_survives_deletion_as_missing() {
    let library = library();
    let track = tracks(&library, &["3.flac"]).remove(0);
    let mut rig = session(&library);
    rig.player.play_snapshot(snapshot(vec![track.clone()]), None);
    library.remove("3.flac");
    let lost: Option<i64> = library
        .store()
        .call(move |conn| {
            conn.query_row("SELECT lost FROM tracks WHERE id = ?1", [&track.id], |row| row.get(0))
        })
        .unwrap()
        .unwrap();
    assert_eq!(lost, Some(1), "kept as missing");
    quit(rig);
}

#[test]
fn unplayable_saved_current_restores_stopped_with_one_notice() {
    let library = library();
    let played = tracks(&library, &["1.flac", "2.flac"]);
    let mut rig = session(&library);
    rig.player.play_snapshot(snapshot(played.clone()), None);
    rig.render(CHUNK);
    rig.player.pause();
    let saved = player(&rig).queue().state();
    quit(rig);
    library.remove("1.flac");

    let mut rig = session(&library);
    rig.render(CHUNK);
    let told = rig.notices();
    assert!(
        matches!(told[..], [Notice::Unplayable { track, .. }] if *track == played[0]),
        "{told:?}"
    );
    assert_eq!(player(&rig).engine().unwrap().position(), None, "nothing loaded");
    assert_eq!(player(&rig).queue().state(), saved);
    let to = Duration::from_millis(250);
    rig.player.seek(to);
    rig.player.pause();
    assert_eq!(player(&rig).position(), Some(to), "the next play starts there");
}

#[test]
fn deleting_the_bound_playlist_unbinds() {
    let library = library();
    let id = playlist(&library, &["1.flac", "2.flac"]);
    let mut rig = session(&library);
    rig.player.play_playlist(id, None).unwrap();
    rig.render(CHUNK);
    let entries = player(&rig).queue().state().entries;
    rig.player.delete_playlist(id).unwrap();
    let deleted = Source::Deleted { name: NAME.into() };
    assert_eq!(rig.player.source(), Some(&deleted));
    assert_eq!(player(&rig).queue().state().entries, entries, "plays on its snapshot");
    quit(rig);
    let rig = session(&library);
    assert_eq!(rig.player.source(), Some(&deleted));
}

#[test]
fn renaming_the_bound_playlist_renames_the_source() {
    let library = library();
    let id = playlist(&library, &["1.flac", "2.flac"]);
    let mut rig = session(&library);
    rig.player.play_playlist(id, None).unwrap();
    assert_eq!(rig.player.rename_playlist(id, " new ".into()).unwrap(), "new");
    let renamed = Source::Playlist { id, name: Some("new".into()) };
    assert_eq!(rig.player.source(), Some(&renamed));
    quit(rig);
    assert_eq!(session(&library).player.source(), Some(&renamed));
}

#[test]
fn filter_results_keep_their_name_across_a_restart() {
    let library = library();
    let ids: Vec<i64> =
        tracks(&library, &["1.flac", "2.flac"]).iter().map(|t| t.id.parse().unwrap()).collect();
    let mut rig = session(&library);
    rig.player.play_filter(&ids, Some(ids[1]), "f".into());
    let filter = Source::Filter { name: "f".into() };
    assert_eq!(rig.player.source(), Some(&filter));
    assert_eq!(rig.player.source().and_then(Source::bound), None, "unbound");
    quit(rig);
    let rig = session(&library);
    assert_eq!(rig.player.source(), Some(&filter));
    assert_eq!(player(&rig).queue().entries().len(), 2);
}

#[test]
fn smart_playlist_plays_as_a_snapshot() {
    let library = library();
    let id = library
        .store()
        .call(|conn| playlists::create(conn, "smart", Some(&FilterSet::default())))
        .unwrap()
        .unwrap();
    let mut rig = session(&library);
    rig.player.play_playlist(id, None).unwrap();
    assert!(!player(&rig).queue().state().entries.is_empty());
    assert_eq!(rig.player.source(), Some(&Source::Smart { id, name: "smart".into() }));
}

#[test]
fn relinking_a_queued_track_moves_the_queue() {
    let library = library();
    let [gone, other] = tracks(&library, &["1.flac", "2.flac"]).try_into().unwrap();
    let mut rig = session(&library);
    rig.player.play_snapshot(snapshot(vec![gone.clone(), other.clone()]), None);
    rig.player.stop();
    library.remove("1.flac");
    let (from, to) = (gone.id.parse().unwrap(), other.id.parse().unwrap());
    rig.player.begin_relink();
    assert!(library.store().call(move |db| store::lost::relink(db, from, to)).unwrap().unwrap());
    // The writer has committed, but the main loop still sees the old track.
    rig.player.push_next(gone, None);
    rig.player.finish_relink(Some((from, to)));
    let named = |rig: &Rig<Session>| -> Vec<TrackRef> {
        player(rig).queue().state().entries.into_iter().map(|entry| entry.track).collect()
    };
    assert_eq!(named(&rig), [other.clone(), other.clone()]);
    quit(rig);
    let restored = session(&library);
    assert_eq!(player(&restored).queue().state().stack, std::slice::from_ref(&other));
    assert_eq!(named(&restored), [other.clone(), other]);
}

#[test]
fn relinking_into_a_track_the_bound_playlist_holds_keeps_it_once() {
    let library = library();
    let [gone, other] = tracks(&library, &["1.flac", "2.flac"]).try_into().unwrap();
    let id = playlist(&library, &["1.flac", "2.flac"]);
    let mut rig = session(&library);
    rig.player.play_playlist(id, None).unwrap();
    rig.player.stop();
    library.remove("1.flac");
    assert!(rig.player.relink(gone.id.parse().unwrap(), other.id.parse().unwrap()).unwrap());
    let in_queue: Vec<_> =
        player(&rig).queue().state().entries.into_iter().map(|entry| entry.track).collect();
    let in_playlist = library.store().call(move |conn| playlists::entries(conn, id));
    let in_playlist: Vec<_> =
        in_playlist.unwrap().unwrap().into_iter().map(|entry| entry.track).collect();
    assert_eq!((in_queue, in_playlist), (vec![other.clone()], vec![other]));
}

#[test]
fn pause_writes_the_position_at_once() {
    let library = library();
    let mut rig = session(&library);
    rig.player.play_snapshot(snapshot(tracks(&library, &["3.flac"])), None);
    rig.render(4410);
    rig.player.pause();
    let position = player(&rig).position();
    let saved = library.store().call(|conn| state::load(conn)).unwrap().unwrap();
    assert_near(position, saved.position);
    quit(rig);
}

#[test]
fn unreadable_saved_state_restores_the_defaults() {
    let library = library();
    library
        .store()
        .call(|conn| {
            conn.execute_batch(
                "INSERT INTO playback_state (id, volume) VALUES (1, 'loud');
                 INSERT INTO track_refs (id, provider, track_id) VALUES (1, 'remote', 'x');
                 INSERT INTO queue_stack (position, ref_id) VALUES (0, 1);",
            )
        })
        .unwrap()
        .unwrap();
    let rig = session(&library);
    assert_eq!(rig.player.volume(), 1.0);
    assert!(player(&rig).queue().is_empty());
    quit(rig);
    let rig = session(&library);
    assert!(player(&rig).queue().is_empty(), "the unread lists are not brought back");
}

/// "Previous" restarts a track played past a few seconds, else goes back; a restored track
/// counts from its saved position.
#[test]
fn previous_restarts_a_track_well_under_way() {
    use app::action::{Playback, run_playback};

    let library = library();
    let played = tracks(&library, &["1.flac", "2.flac"]);
    let mut rig = session(&library);
    rig.player.play_snapshot(snapshot(played.clone()), Some(EntryId(2)));
    rig.render(CHUNK);
    rig.player.pause();
    quit(rig);
    // Fixtures last under a second; a saved position stands in for a long listen.
    library
        .store()
        .call(|conn| conn.execute("UPDATE playback_state SET position_ms = 10000", []))
        .unwrap()
        .unwrap();

    let mut rig = session(&library);
    run_playback(Playback::Previous, &mut rig.player);
    let current = |rig: &Rig<Session>| player(rig).queue().current().map(|pick| pick.track.clone());
    assert_eq!(current(&rig), Some(played[1].clone()), "same track");
    assert_near(player(&rig).position(), Duration::ZERO);
    run_playback(Playback::Previous, &mut rig.player);
    rig.render(CHUNK);
    assert_eq!(current(&rig), Some(played[0].clone()), "the one before");
    quit(rig);
}

#[test]
#[ignore = "release measurements via scripts/performance"]
#[allow(clippy::print_stdout, reason = "reports the measured timings")]
fn reorder_benchmark() {
    // Each run includes both the playlist edit and persistence of the bound queue.
    const BATCHES: usize = 5;
    const RUNS: u32 = 10;
    for size in [5_000, 50_000] {
        let library = library();
        let tracks: Vec<_> = (0..size)
            .map(|n| (TrackRef { provider: "remote".into(), id: n.to_string() }, None))
            .collect();
        let id = library
            .store()
            .call(move |conn| {
                let id = playlists::create(conn, NAME, None)?;
                playlists::add(conn, id, &tracks)?;
                anyhow::Ok(id)
            })
            .unwrap()
            .unwrap();
        let mut rig = session(&library);
        rig.player.play_playlist(id, None).unwrap();
        let entry = player(&rig).queue().entries()[size / 2].id;
        for batch in 0..BATCHES {
            let first = size / 2 + 1 + batch * RUNS as usize;
            let started = std::time::Instant::now();
            for to in (first..).take(RUNS as usize) {
                let moved = move |conn: &mut _| playlists::move_entry(conn, id, entry, to);
                rig.player.edit_playlist(id, moved).unwrap();
            }
            // Include the last queued write in the batch.
            library.store().call(|_| ()).unwrap();
            let each = started.elapsed() / RUNS;
            println!("SAMPLE {} reorder/{size}/per-write", each.as_nanos());
        }
    }
}

#[test]
fn an_unread_queue_survives_scalar_changes_until_explicit_replacement() {
    let lib = library();
    let mut rig = session(&lib);
    let list = tracks(&lib, &["1.flac", "2.flac"]);
    rig.player.play_snapshot(snapshot(list.clone()), None);
    quit(rig);
    let unread = || {
        lib.store()
            .call(|db| db.execute_batch("CREATE TEMP TABLE queue_entries (dummy INT)").unwrap())
            .unwrap();
        let rig = session(&lib);
        lib.store().call(|db| db.execute_batch("DROP TABLE temp.queue_entries").unwrap()).unwrap();
        rig
    };
    let mut rig = unread();
    rig.player.set_volume(0.25);
    quit(rig);
    let saved = || lib.store().call(|db| state::load(db).unwrap().queue.entries).unwrap();
    assert_eq!(saved().len(), 2);
    let mut rig = unread();
    let track = TrackRef { provider: "remote".into(), id: "next".into() };
    let info = provider::TrackInfo { title: Some("Next".into()), ..Default::default() };
    rig.player.push_next(track.clone(), Some(info.clone()));
    rig.player.play_snapshot(snapshot(list[1..].to_vec()), None);
    quit(rig);
    assert_eq!(saved()[0].track, list[1]);
    let tags = lib.store().call(move |db| store::refs::tags(db, &track).unwrap()).unwrap();
    assert_eq!(tags, Some(info));
}

#[test]
fn a_failed_source_write_survives_a_scalar_save_and_quit() {
    let lib = library();
    let mut rig = session(&lib);
    let status = rig.player.save_status();
    let sql = |s: &'static str| lib.store().call(move |db| db.execute_batch(s).unwrap()).unwrap();
    sql(
        "CREATE TEMP TRIGGER fail BEFORE INSERT ON queue_entries BEGIN SELECT RAISE(ABORT,'full'); END;",
    );
    rig.player.play_snapshot(snapshot(tracks(&lib, &["1.flac", "2.flac"])), None);
    rig.player.set_volume(0.25);
    sql("DROP TRIGGER fail");
    assert!(status.failed());
    quit(rig);
    let saved = lib.store().call(|db| state::load(db).unwrap()).unwrap();
    assert!(!status.failed());
    assert_eq!(saved.volume, 0.25);
    assert_eq!(saved.queue.entries.len(), 2);
}

#[test]
fn retry_keeps_the_bound_snapshot_even_if_the_playlist_changes() {
    let lib = library();
    let id = playlist(&lib, &["1.flac", "2.flac"]);
    let mut rig = session(&lib);
    lib.store().call(|db| db.execute_batch("CREATE TEMP TRIGGER fail BEFORE INSERT ON queue_entries BEGIN SELECT RAISE(ABORT,'full'); END;").unwrap()).unwrap();
    rig.player.play_playlist(id, None).unwrap();
    lib.store()
        .call(move |db| {
            db.execute_batch("DROP TRIGGER fail").unwrap();
            playlists::delete(db, id).unwrap();
        })
        .unwrap();
    quit(rig);
    assert_eq!(lib.store().call(|db| state::load(db).unwrap().queue.entries.len()).unwrap(), 2);
}
