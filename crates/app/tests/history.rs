//! Which listening counts as a play, and playing from the history.

mod common;

use std::time::{Duration, SystemTime};

use common::*;
use playback::session::Session;
use playback::state::Source;
use queue::{EntryId, Repeat};
use store::history;
use store::playlists::{self, Entry, Kind, PlaylistId};

/// Between two looks at the position, as the main loop's tick.
const TICK: usize = 2205;

fn library() -> Library {
    Library::new(
        &[("1.flac", engine_fixture("sine.flac")), ("img.flac", engine_fixture("sine.flac"))],
        &[],
    )
}

fn session(library: &Library) -> Rig<Session> {
    let store = library.store();
    Rig::new(library).map(|player| Session::restore(player, store).unwrap())
}

fn play(rig: &mut Rig<Session>, library: &Library) {
    let track = library.entries(&[("1.flac", 0)]).remove(0).track;
    rig.player.play_snapshot(vec![Entry { id: EntryId(1), track, info: None }], None);
}

/// Plays counted while rendering `frames`.
fn listen(rig: &mut Rig<Session>, frames: usize) -> usize {
    let mut plays = 0;
    for _ in 0..frames.div_ceil(TICK) {
        rig.render(TICK);
        plays += usize::from(rig.player.take_played().is_some());
    }
    plays
}

#[test]
fn half_a_track_counts_once_per_pass() {
    let library = library();
    let mut rig = session(&library);
    play(&mut rig, &library);
    rig.player.set_repeat(Repeat::One);
    assert_eq!(listen(&mut rig, SINE / 3), 0);
    assert_eq!(listen(&mut rig, SINE / 2), 1);
    assert_eq!(listen(&mut rig, SINE), 1, "the next pass counts anew");
}

#[test]
fn a_restored_track_counts_only_what_is_heard_since() {
    let library = library();
    let mut rig = session(&library);
    play(&mut rig, &library);
    rig.player.seek(Duration::from_millis(400));
    assert_eq!(listen(&mut rig, TICK), 0);
    rig.player.pause();
    drop(rig.map(Session::shutdown));
    let mut rig = session(&library);
    assert_eq!(listen(&mut rig, SINE), 0, "started paused, past the middle");
}

#[test]
fn the_history_plays_as_a_snapshot_without_tracks_that_are_gone() {
    let library = library();
    let pairs = [("1.flac", 0), ("img.flac", 1), ("img.flac", 2)];
    let tracks: Vec<_> = library.entries(&pairs).into_iter().map(|entry| entry.track).collect();
    let played = tracks.clone();
    let id: PlaylistId = library
        .store()
        .call(move |conn| {
            for track in &played {
                history::record(conn, track, SystemTime::now())?;
            }
            let lists = playlists::list(conn)?;
            anyhow::Ok(lists.into_iter().find(|list| list.kind == Kind::History).unwrap().id)
        })
        .unwrap()
        .unwrap();
    library.remove("1.flac");
    let mut rig = session(&library);
    rig.player.play_playlist(id, None).unwrap();
    let queued: Vec<_> =
        rig.player.player().queue().entries().iter().map(|entry| entry.track.clone()).collect();
    assert_eq!(queued, [tracks[2].clone(), tracks[1].clone()]);
    drop(rig.map(Session::shutdown));
    let rig = session(&library);
    assert_eq!(rig.player.source(), Some(&Source::History));
    assert_eq!(rig.player.bound(), None);
}
