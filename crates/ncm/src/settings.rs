use crate::{ID, strings};
use provider::settings::{DefaultValue, Field, Schema, Value, Values};

macro_rules! levels {
    ($($level:ident = $name:literal),*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub enum NcmQuality { $($level),* }

        impl NcmQuality {
            pub const ALL: &[Self] = &[$(Self::$level),*];
            const NAMES: &[&str] = &[$($name),*];

            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$level => $name),* }
            }
        }
    }
}

levels!(Standard = "standard", Exhigh = "exhigh", Lossless = "lossless", Hires = "hires");

const QUALITY: Field = Field {
    key: "quality",
    label: strings::QUALITY.0,
    explanation: strings::QUALITY.1,
    default: DefaultValue::Choice {
        value: NcmQuality::Lossless.as_str(),
        choices: NcmQuality::NAMES,
    },
};
const REGION: Field = Field {
    key: "region_unblock",
    label: strings::REGION_UNBLOCK.0,
    explanation: strings::REGION_UNBLOCK.1,
    default: DefaultValue::Toggle(false),
};
const IP: Field = Field {
    key: "real_ip",
    label: strings::REAL_IP.0,
    explanation: strings::REAL_IP.1,
    default: DefaultValue::Ip(None),
};
pub const SCHEMA: Schema =
    Schema { id: ID, section: "ncm", title: strings::NETEASE, fields: &[QUALITY, REGION, IP] };

#[derive(Debug, Clone, Copy)]
pub struct NcmConfig {
    pub quality: NcmQuality,
    pub region_unblock: bool,
    pub real_ip: Option<std::net::Ipv4Addr>,
}
impl Default for NcmConfig {
    fn default() -> Self {
        Self::from(&Values::default())
    }
}
impl From<&Values> for NcmConfig {
    fn from(values: &Values) -> Self {
        let get = |f: &Field| values.get(SCHEMA.section, f);
        let (Value::Choice(level), Value::Toggle(region_unblock), Value::Ip(real_ip)) =
            (get(&QUALITY), get(&REGION), get(&IP))
        else {
            unreachable!("validated provider fields")
        };
        let quality = NcmQuality::ALL
            .iter()
            .copied()
            .find(|q| q.as_str() == level)
            .expect("validated quality");
        Self { quality, region_unblock, real_ip }
    }
}
