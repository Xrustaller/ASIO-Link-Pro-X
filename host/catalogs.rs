use std::{collections::BTreeMap, env, fmt::Write, fs, path::Path};

type Translations = BTreeMap<String, String>;

// Both app.lang and Inno Setup custom messages are UTF-8 key/value files.
fn read_catalog(path: &Path) -> Translations {
    let source =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut entries = Translations::new();
    for (line_index, line) in source.trim_start_matches('\u{feff}').lines().enumerate() {
        if line.is_empty() || line.starts_with('#') || line == "[CustomMessages]" {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("{}:{} expected key=value", path.display(), line_index + 1));
        assert!(
            !value.is_empty()
                && (key == "@name"
                    || key
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')),
            "Invalid entry {}:{key}",
            path.display()
        );
        // Decode the two escapes used by multiline labels and file filters.
        let text = value.replace("\\n", "\n").replace("\\0", "\0");
        assert!(
            entries.insert(key.to_owned(), text).is_none(),
            "Duplicate {}:{key}",
            path.display()
        );
    }
    entries
}

// Setup uses positional %1 fields. App messages use Rust's {name:format}.
// Compare sorted lists so translations can reorder fields but cannot drop repeats.
fn placeholders(value: &str, is_setup: bool) -> Vec<&str> {
    let mut fields: Vec<_> = if is_setup {
        value
            .split('%')
            .skip(1)
            .map(|field| {
                field
                    .split_at(field.bytes().take_while(u8::is_ascii_digit).count())
                    .0
            })
            .collect()
    } else {
        value
            .split('{')
            .skip(1)
            .map(|field| field.split_once('}').expect("unclosed placeholder").0)
            .collect()
    };
    fields.sort_unstable();
    fields
}

fn validate(code: &str, entries: &Translations, reference: &Translations, is_setup: bool) {
    for (key, english) in reference {
        let text = entries
            .get(key)
            .unwrap_or_else(|| panic!("{code}: missing {key}"));
        assert_eq!(
            placeholders(text, is_setup),
            placeholders(english, is_setup),
            "{code}: placeholders in {key}"
        );
        // Windows file dialog filters alternate labels and wildcard patterns.
        assert_eq!(
            text.split('\0').step_by(2).count(),
            english.split('\0').step_by(2).count(),
            "{code}: filter labels in {key}"
        );
        assert!(
            text.split('\0')
                .skip(1)
                .step_by(2)
                .eq(english.split('\0').skip(1).step_by(2)),
            "{code}: changed file pattern in {key}"
        );
    }
    for key in entries.keys() {
        assert!(reference.contains_key(key), "{code}: unknown {key}");
    }
}

pub fn generate() {
    let locales = Path::new("../locales");
    println!("cargo:rerun-if-changed={}", locales.display());
    let mut codes: Vec<_> = fs::read_dir(locales)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.join("app.lang").is_file())
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    // Preserve the existing combo box order. Only codes are persisted.
    codes.sort_by_key(|code| {
        (
            match code.as_str() {
                "ru" => 0,
                "en" => 1,
                _ => 2,
            },
            code.clone(),
        )
    });
    assert_eq!(codes.first().map(String::as_str), Some("ru"));
    let english_app = read_catalog(&locales.join("en/app.lang"));
    let english_setup = read_catalog(&locales.join("en/setup.isl"));
    let mut generated = String::from("pub const LANGUAGES:&[(&str,&str)] = &[\n");
    let mut catalogs = vec![];
    for code in codes {
        let directory = locales.join(&code);
        let strings = read_catalog(&directory.join("app.lang"));
        validate(&code, &strings, &english_app, false);
        validate(
            &code,
            &read_catalog(&directory.join("setup.isl")),
            &english_setup,
            true,
        );
        writeln!(generated, "({code:?},{:?}),", strings["@name"]).unwrap();
        catalogs.push(strings);
    }
    generated.push_str("];\npub mod messages {\n");
    for key in english_app
        .keys()
        .filter(|key| !key.starts_with("FMT_") && key.as_str() != "@name")
    {
        let values: Vec<_> = catalogs.iter().map(|catalog| &catalog[key]).collect();
        writeln!(
            generated,
            "pub const {key}:[&str;{}]={values:?};",
            values.len()
        )
        .unwrap();
    }
    // Keep format! at the call site for compile-time type and argument checks.
    generated.push_str("}\n#[macro_export]\nmacro_rules! local_format {\n");
    for key in english_app.keys().filter(|key| key.starts_with("FMT_")) {
        writeln!(
            generated,
            "({key} $($args:tt)*) => {{ match $crate::i18n::language().index() {{"
        )
        .unwrap();
        for (index, catalog) in catalogs.iter().enumerate() {
            writeln!(
                generated,
                "{index} => format!({:?} $($args)*),",
                catalog[key]
            )
            .unwrap();
        }
        generated.push_str("_ => unreachable!(), } };\n");
    }
    generated.push_str("}\n");
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("catalogs.rs"),
        generated,
    )
    .unwrap();
}
