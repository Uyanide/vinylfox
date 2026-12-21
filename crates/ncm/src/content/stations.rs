use provider::{BoxFuture, Error, SearchTrack, Stations, TrackRef};
use serde::Deserialize;
use serde_json::json;

use super::invalid;
use crate::{Endpoint, Ncm, Transport, catalog::Id, strings};

const RADIO_BATCH: usize = 3;
const DISABLED: u8 = 2;
const RADIO: Endpoint =
    Endpoint { transport: Transport::Eapi, ..Endpoint::personal("radio", "/api/v1/radio/get") };
const SETTINGS: Endpoint = Endpoint::personal("settings", "/api/user/setting");

#[derive(Deserialize)]
struct RadioReply {
    #[serde(deserialize_with = "crate::nullable_list")]
    data: Vec<Id>,
}

#[derive(Deserialize)]
struct Preferences {
    setting: Setting,
}
#[derive(Deserialize)]
struct Setting {
    #[serde(rename = "personalServiceSetting")]
    personalization: Option<u8>,
}

impl Stations for Ncm {
    fn personalization_hint(&self) -> Option<&'static str> {
        Some(strings::PERSONALIZATION)
    }

    fn batch<'a>(
        &'a self,
        id: &'a str,
        _: Option<&'a TrackRef>,
    ) -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>> {
        Box::pin(async move {
            if !strings::MODES.iter().any(|m| m.0 == id) {
                return Err(invalid());
            }
            let (epoch, _) = self.listener()?;
            let reply: RadioReply =
                self.request(epoch, RADIO, json!({"mode":id,"limit":RADIO_BATCH})).await?;
            if reply.data.is_empty() {
                match self.request::<Preferences>(epoch, SETTINGS, json!({})).await {
                    Ok(p) if p.setting.personalization == Some(DISABLED) => {
                        return Err(Error::PersonalizationDisabled);
                    }
                    Err(e @ (Error::SignInRequired | Error::Expired(_))) => return Err(e),
                    _ => {}
                }
            }
            self.listed(epoch, reply.data).await
        })
    }
}
