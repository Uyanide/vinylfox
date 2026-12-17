#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    use crate::library::tests::{
        REFERENCED, SCENARIOS, open_store, reference, scenario_root, separators, track_ids,
    };
    use crate::playlists;
    use store::{lost::*, refs};

    #[test]
    fn relinking_a_broken_track_moves_its_references() {
        let dir = tempfile::tempdir().unwrap();
        let root = scenario_root(dir.path());
        let store = open_store(dir.path());
        let handle = store.handle();
        let roots = [root.clone()];
        let sync = || crate::library::sync(&handle, &roots, &separators(), &AtomicBool::new(false));
        sync().unwrap();
        let broken = reference(&handle, &root, REFERENCED);
        let ambiguous = SCENARIOS.iter().find(|s| s.name.contains("two identical")).unwrap();
        (ambiguous.change)(&root);
        sync().unwrap();
        let ids = track_ids(&handle, &root);
        let (b, c) = (ids[Path::new("b/x.flac")], ids[Path::new("c/x.flac")]);
        assert_eq!(handle.call(move |conn| candidates(conn, broken)).unwrap().unwrap(), [b, c]);

        assert!(!handle.call(move |conn| relink(conn, b, c)).unwrap().unwrap(), "b is not lost");
        // Favorites holds both: relinking leaves `b` there once.
        reference(&handle, &root, "b/x.flac");
        assert!(handle.call(move |conn| relink(conn, broken, b)).unwrap().unwrap());
        let favorites = handle
            .call(|conn| {
                let id = playlists::favorites(conn)?;
                playlists::entries(conn, id)
            })
            .unwrap()
            .unwrap();
        let tracks: Vec<_> = favorites.into_iter().map(|entry| entry.track).collect();
        assert_eq!(tracks, [refs::local(b)]);
        assert!(!track_ids(&handle, &root).values().any(|&id| id == broken), "lost row goes");
        store.close();
    }
}
