//! Commands settled by an input precede the command it produces. Only visible rows
//! depend on a completed frame; other work must progress while output is blocked.

use super::*;

pub enum Step {
    Poll,
    BeforeDraw,
    Input(Input),
    Drawn,
    Closing,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub enum Input {
    Tick,
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
}

pub enum Query {
    Lyrics(lyrics::picker::Request),
    Search(crate::search::Request),
    Filter(FilterRequest),
    Candidates(CandidateRequest),
    Playlists(PlaylistsRequest),
}

pub enum Effect {
    Query(Query),
    Rows(Vec<TrackRef>),
    Input(Outcome),
}

impl Ui {
    pub fn update(&mut self, step: Step, view: &View, now: Instant) -> Vec<Effect> {
        let mut effects = Vec::new();
        match step {
            Step::Poll => {
                if self.words.follow(view, now) {
                    effects.push(Effect::Input(Outcome::Redraw));
                }
                let outcome = self.poll_lyrics(view);
                if outcome != Outcome::Ignored {
                    effects.push(Effect::Input(outcome));
                }
            }
            Step::BeforeDraw => {
                let mut query = |q| effects.push(Effect::Query(q));
                for search in self.search_requests(now) {
                    query(Query::Search(search));
                }
                if let Some(filter) = self.take_filter_request() {
                    query(Query::Filter(filter));
                }
                if let Some(request) = self.take_candidates_request() {
                    query(Query::Candidates(request));
                }
                for read in self.take_playlists_requests() {
                    query(Query::Playlists(read));
                }
            }
            Step::Drawn => {
                let rows = self.take_wanted();
                if !rows.is_empty() {
                    effects.push(Effect::Rows(rows));
                }
            }
            Step::Closing => {
                while let Some(command) = self.take_command(None) {
                    effects.push(Effect::Input(Outcome::Run(command)));
                }
            }
            Step::Input(input) => {
                if self.tick(now) {
                    effects.push(Effect::Input(Outcome::Redraw));
                }
                let outcome = match input {
                    Input::Key(key) => self.key(key, view, now),
                    Input::Mouse(mouse) => self.mouse(mouse, view, now),
                    Input::Paste(text) => self.paste(&text),
                    Input::Tick => Outcome::Ignored,
                };
                if let Some(command) = self.take_command(Some(now)) {
                    effects.push(Effect::Input(Outcome::Run(command)));
                }
                if let Some(Overlay::Settings(settings)) = &mut self.overlay
                    && let Some((id, action)) = settings.request.take()
                {
                    let state = self.accounts.get_mut(id).expect("registered account");
                    state.auth_seq += 1;
                    effects.push(Effect::Query(Query::Search(crate::search::Request::Auth {
                        provider: id,
                        action,
                        seq: state.auth_seq,
                    })));
                }
                if outcome != Outcome::Ignored {
                    effects.push(Effect::Input(outcome));
                }
            }
        }
        if let Some(Overlay::Lyrics(picker)) = &mut self.overlay {
            effects.extend(picker.requests().map(|request| Effect::Query(Query::Lyrics(request))));
        }
        effects
    }
}
