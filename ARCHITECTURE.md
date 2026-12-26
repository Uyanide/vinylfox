# Architecture

How the crates fit together and what holds across them. What one module does is in its own header; names here are for symbol search.

## Map

| Crate | Role |
|---|---|
| `provider` | What a source of tracks implements: resolving, search, lyrics, artwork, stations |
| `ncm` | The NetEase provider, an optional feature |
| `library` | The local provider, and the thread that scans and indexes the configured roots |
| `engine` | Decodes and outputs one track and its successor |
| `queue` | What plays next, as pure state |
| `store` | The SQLite database and the queries on it |
| `playback` | Joins queue, engine and providers into a session that survives restarts |
| `lrc`, `lyrics` | Parsing timed lyrics; finding them |
| `config`, `text` | The config schema and keys; name matching |
| `ui` | Pages, input and drawing; asks for changes with `Command` |
| `app` | The binary: main loop, threads, terminal, OS integration, running each `Command` |

## Processes

On Linux and macOS a terminal and the player are processes apart. The one the user starts probes the terminal, reads input and writes finished frames (`daemon::client`, `terminal::host`). The player holds everything else, a `Front` for each terminal included, and outlives them if asked to (`Lifetime`). They talk over a socket in the data dir with the messages of `link`. On Windows, and where the data dir takes no socket, both halves run in one process and pass the same messages.

The data dir's lock decides who the player is; only its holder touches the socket file. Between builds only the greeting (`daemon::Hello`, `daemon::Answer`) and the command line that a restart uses (`daemon::start::exec`) have to stay understood.

## Invariants

- `provider` depends on no crate, ours or foreign: out-of-tree providers build on it.
- `engine` never sees the queue or the `Provider` trait, only a resolved `Source`.
- The main loop never waits on the network, the database or the terminal. That work runs on the tokio runtime or a dedicated thread and comes back as an `AppEvent`.
- A reply can arrive after what it was asked for is gone. It carries what identifies its request, and the receiver drops it when that no longer matches.
- One connection writes the database, on the store thread. Everything else submits jobs to `StoreHandle` or reads through `store::open_reader`; a second writer would make the main loop's edits wait on a scan.
- Unless a panic ends the process, edits the user made are written before it exits, even past `QUIT_BUDGET`. Nothing that can stall, the terminal included, may come before the final save.
- Playback, library or page state never crosses the socket, only input and frames: a page can change without a protocol to change with it.
- A setting lives only in the config file, never also in the database, so no value has two sources.
- Nothing writes below a library root: the watcher would take it for a change and sync again.
