//! Static definitions are available before any client is constructed.
use std::net::Ipv4Addr;

#[derive(Debug, Clone, Copy)]
pub enum Section {
    Reserved(&'static str),
    Active(&'static Schema),
}
impl Section {
    pub fn key(self) -> &'static str {
        match self {
            Self::Reserved(key) => key,
            Self::Active(schema) => schema.section,
        }
    }
}

#[derive(Debug)]
pub struct Schema {
    pub id: &'static str,
    pub section: &'static str,
    pub title: &'static str,
    pub fields: &'static [Field],
}

#[derive(Debug, PartialEq, Eq)]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub explanation: &'static str,
    pub default: DefaultValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultValue {
    Choice { value: &'static str, choices: &'static [&'static str] },
    Toggle(bool),
    Ip(Option<Ipv4Addr>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value {
    Choice(&'static str),
    Toggle(bool),
    Ip(Option<Ipv4Addr>),
}
impl Field {
    pub fn initial(&self) -> Value {
        match self.default {
            DefaultValue::Choice { value, .. } => Value::Choice(value),
            DefaultValue::Toggle(v) => Value::Toggle(v),
            DefaultValue::Ip(v) => Value::Ip(v),
        }
    }
}

#[derive(Debug, Default)]
pub struct Values(std::collections::BTreeMap<(&'static str, &'static str), Value>);
impl Values {
    pub fn set(&mut self, section: &'static str, field: &'static Field, value: Value) {
        self.0.insert((section, field.key), value);
    }
    pub fn get(&self, section: &'static str, field: &Field) -> Value {
        self.0.get(&(section, field.key)).copied().unwrap_or_else(|| field.initial())
    }
}
