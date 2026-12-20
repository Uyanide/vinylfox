use std::time::{SystemTime, UNIX_EPOCH};

use aes::cipher::{BlockModeEncrypt, KeyInit, block_padding::Pkcs7};
use md5::{Digest, Md5};
use reqwest::{
    Client, Request,
    header::{CONTENT_TYPE, COOKIE, REFERER, USER_AGENT},
};
use serde_json::{Value, json};

use crate::session::Identity;

pub(super) const SITE: &str = "https://music.163.com";
const DESKTOP: &str = "https://interfacepc.music.163.com";
pub(super) const WEB_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15";
const VERSION: &str = "3.1.17.204416";
const KEY: &[u8; 16] = b"e82ckenh8dichen8";
const SEPARATOR: &str = "-36cd479b6b5-";

#[derive(Clone, Copy)]
pub(super) enum Transport {
    Api,
    Eapi,
}

fn encrypt(path: &str, text: &str) -> String {
    let digest = hex::encode(Md5::digest(format!("nobody{path}use{text}md5forencrypt")));
    let plain = format!("{path}{SEPARATOR}{text}{SEPARATOR}{digest}");
    let cipher = ecb::Encryptor::<aes::Aes128>::new(KEY.into());
    hex::encode_upper(cipher.encrypt_padded_vec::<Pkcs7>(plain.as_bytes()))
}

// Keep a single address for the client lifetime, including login attempts.
pub(super) fn region_ip() -> std::net::Ipv4Addr {
    const PREFIX: [u8; 3] = [211, 161, 62];
    std::net::Ipv4Addr::new(PREFIX[0], PREFIX[1], PREFIX[2], fastrand::u8(1..255))
}

pub(super) fn build(
    client: &Client,
    transport: Transport,
    path: &str,
    params: &Value,
    identity: &Identity,
    region: Option<std::net::Ipv4Addr>,
) -> reqwest::Result<Request> {
    let request = match transport {
        Transport::Api => {
            let mut req =
                client.get(format!("{SITE}{path}")).query(params).header(USER_AGENT, WEB_UA);
            if !identity.cookies.is_empty() {
                let cookies =
                    identity.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>();
                req = req.header(COOKIE, cookies.join("; "));
            }
            req
        }
        Transport::Eapi => {
            // Risk control checks the desktop UA, host and client header together.
            let ua = format!(
                "Mozilla/5.0 (Windows NT 10.0; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) Safari/537.36 Chrome/91.0.4472.164 NeteaseMusicDesktop/{VERSION}"
            );
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            let mut header = json!({
                "osver":"Microsoft-Windows-10-Professional-build-19045-64bit",
                "os":"pc", "appver":VERSION, "versioncode":"140", "resolution":"1920x1080",
                "channel":"netease", "deviceId":identity.device, "mobilename":"",
                "buildver":now.as_secs().to_string(),
                "requestId":format!("{}_{:04}",now.as_millis(),fastrand::u16(..1000)), "__csrf":""
            });
            for (k, v) in &identity.cookies {
                header[k] = json!(v);
            }
            let cookies = header
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, value)| {
                    let encoded: String =
                        url::form_urlencoded::byte_serialize(value.as_str().unwrap().as_bytes())
                            .collect();
                    format!("{key}={encoded}")
                })
                .collect::<Vec<_>>();
            let mut data = params.clone();
            data["header"] = header;
            data["e_r"] = json!(false);
            let route = path.replacen("/api/", "/eapi/", 1);
            client
                .post(format!("{DESKTOP}{route}"))
                .header(USER_AGENT, ua)
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(COOKIE, cookies.join("; "))
                .body(format!("params={}", encrypt(path, &data.to_string())))
        }
    };
    let request = if let Some(ip) = region {
        request.header("X-Real-IP", ip.to_string()).header("X-Forwarded-For", ip.to_string())
    } else {
        request
    };
    let mut request = request.header(REFERER, format!("{SITE}/")).build()?;
    if let Some(cookie) = request.headers_mut().get_mut(COOKIE) {
        cookie.set_sensitive(true);
    }
    Ok(request)
}

#[test]
fn desktop_vector() {
    // Independently generated with Node's crypto.createCipheriv (aes-128-ecb).
    assert_eq!(
        encrypt("/api/v3/song/detail", r#"{"c":"[]"}"#),
        concat!(
            "11675D69CF25E0559750EF4BF81ECC680607C372872A3914F346ED123220A487",
            "CE43B5EB0A6F45B93FA54F22B4AAF4CE11E87064F7666BA4988B0E5DA7F03F96",
            "D8652F4E0B4E049DA480B67D00BBA3E01D47E96DC454504D99FF1449FCA593C7"
        )
    );
}
