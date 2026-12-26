//! Catalog reads against a provider's search, browse and saved collections.

use super::*;

#[derive(Debug, Clone)]
pub enum Job {
    Page { query: String, kind: SearchKind, offset: usize, limit: usize },
    Open(Collection),
    Sections(Option<String>),
    Section(String),
    BrowseTracks(Collection),
    Library,
    SavedTracks(Collection),
}

#[derive(Debug)]
pub enum Response {
    Sections(Vec<Section>),
    Section(SectionPage),
    Library(Vec<SavedCollection>),
    Page(SearchPage),
    Tracks(Vec<SearchTrack>),
}

impl Job {
    pub async fn fetch(self, provider: &dyn Provider) -> Result<Response, Error> {
        let missing = || Error::Other("missing capability".into());
        let browse = || provider.browse().ok_or_else(missing);
        let library = || provider.library().ok_or_else(missing);
        let search = || provider.search().ok_or_else(missing);
        match self {
            Job::Sections(page) => {
                browse()?.sections(page.as_deref()).await.map(Response::Sections)
            }
            Job::Section(page) => browse()?.section(&page).await.map(Response::Section),
            Job::BrowseTracks(list) => browse()?.tracks(&list).await.map(Response::Tracks),
            Job::Library => library()?.collections().await.map(Response::Library),
            Job::SavedTracks(list) => library()?.tracks(&list).await.map(Response::Tracks),
            Job::Page { query, kind, offset, limit } => {
                let page = search()?.page(&query, kind, offset, limit).await?;
                let actual = page.items.kind();
                if actual != kind {
                    return Err(Error::Other(
                        format!("requested {kind:?} at offset {offset}, received {actual:?}")
                            .into(),
                    ));
                }
                Ok(Response::Page(page))
            }
            Job::Open(list) => search()?.tracks(&list).await.map(Response::Tracks),
        }
    }
}
