use super::*;
use provider::settings::{DefaultValue, Value};
use toml_edit::Item;

pub(super) fn validate(sections: &[Section]) -> Result<()> {
    for (i, &section) in sections.iter().enumerate() {
        let key = section.key();
        anyhow::ensure!(
            !matches!(
                key,
                "log"
                    | "library"
                    | "playback"
                    | "cache"
                    | "terminal"
                    | "ui"
                    | "lyrics"
                    | "keybindings"
            ) && !sections[..i].iter().any(|s| s.key() == key),
            "duplicate config section {key}"
        );
        if let Section::Active(schema) = section {
            anyhow::ensure!(
                !sections[..i]
                    .iter()
                    .any(|s| matches!(s,Section::Active(other) if other.id==schema.id)),
                "duplicate provider {}",
                schema.id
            );
            for (j, f) in schema.fields.iter().enumerate() {
                anyhow::ensure!(
                    !schema.fields[..j].iter().any(|other| other.key == f.key),
                    "duplicate field {key}.{}",
                    f.key
                );
                if let DefaultValue::Choice { value, choices } = f.default {
                    anyhow::ensure!(choices.contains(&value), "invalid default {key}.{}", f.key);
                }
            }
        }
    }
    Ok(())
}

pub(super) fn decode(
    src: &str,
    file: &Path,
    config: &mut Config,
    warnings: &mut Vec<String>,
) -> Result<()> {
    if config.sections.is_empty() {
        return Ok(());
    }
    let doc = toml_edit::Document::parse(src)?;
    let line = |item: &Item| src[..item.span().map_or(0, |s| s.start)].matches('\n').count() + 1;
    let shown = file.display();
    for &section in config.sections {
        let Section::Active(schema) = section else { continue };
        let key = schema.section;
        let Some(item) = doc.as_item().get(key) else { continue };
        let table = item
            .as_table_like()
            .with_context(|| format!("{shown}:{}: key `{key}`: expected table", line(item)))?;
        for (name, item) in table.iter() {
            let Some(field) = schema.fields.iter().find(|f| f.key == name) else {
                warnings.push(format!("{shown}: unknown key `{key}.{name}`"));
                continue;
            };
            let value = match field.default {
                DefaultValue::Choice { choices, .. } => {
                    choices.iter().copied().find(|v| Some(*v) == item.as_str()).map(Value::Choice)
                }
                DefaultValue::Toggle(_) => item.as_bool().map(Value::Toggle),
                DefaultValue::Ip(_) => {
                    item.as_str().and_then(|s| s.parse().ok()).map(|v| Value::Ip(Some(v)))
                }
            }
            .with_context(|| {
                format!("{shown}:{}: key `{key}.{name}`: invalid value", line(item))
            })?;
            config.providers.set(key, field, value);
        }
    }
    Ok(())
}

#[test]
fn opaque_until_enabled() {
    use provider::settings::*;
    const ON: &[Section] = &[Section::Active(&Schema {
        id: "a/b",
        section: "a.b",
        title: "A",
        fields: &[Field {
            key: "flag",
            label: "flag",
            explanation: "",
            default: DefaultValue::Toggle(false),
        }],
    })];
    const OFF: &[Section] = &[Section::Reserved("a.b")];
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for src in ["other=true\n\n'a.b'.flag=42\n", "other=true\n\n'a.b'={flag=42}\n"] {
        fs::write(&path, src).unwrap();
        let mut loaded = load(&path, true, OFF).unwrap();
        assert_eq!(loaded.warnings.len(), 1);
        Setting::Spectrum.save(&mut loaded.config, &path, crate::Value::Toggle(false)).unwrap();
        assert!(load(&path, true, ON).unwrap_err().to_string().contains(":3: key `a.b.flag`"));
    }
    for sections in [ON, OFF] {
        assert!(parse_with("'a.b' = {", &path, sections).is_err());
    }
    assert_eq!(parse_with("'a.b'.flg=true", &path, ON).unwrap().warnings.len(), 1);
}
