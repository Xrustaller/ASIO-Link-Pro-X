use std::{collections::BTreeMap, env, fmt::Write, fs, path::Path};

type Strings = BTreeMap<String, String>;

fn read(path: &Path) -> Strings {
    let source = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut entries = Strings::new();
    for (i, line) in source.trim_start_matches('\u{feff}').lines().enumerate() {
        if line.is_empty() || line.starts_with('#') || line == "[CustomMessages]" {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("{}:{} expected key=value", path.display(), i + 1));
        assert!(
            !value.is_empty()
                && (key == "@name" || key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')),
            "Invalid entry {}:{key}",
            path.display()
        );
        let text = value.replace("\\n", "\n").replace("\\0", "\0");
        assert!(
            entries.insert(key.to_owned(), text).is_none(),
            "Duplicate {}:{key}",
            path.display()
        );
    }
    entries
}

fn placeholders(value: &str, setup: bool) -> Vec<&str> {
    let mut fields: Vec<_> = if setup {
        value
            .split('%')
            .skip(1)
            .map(|s| {
                s.split_at(s.bytes().take_while(u8::is_ascii_digit).count())
                    .0
            })
            .collect()
    } else {
        value
            .split('{')
            .skip(1)
            .map(|s| s.split_once('}').expect("unclosed placeholder").0)
            .collect()
    };
    fields.sort_unstable();
    fields
}

fn validate(code: &str, entries: &Strings, reference: &Strings, setup: bool) {
    for (key, english) in reference {
        let text = entries
            .get(key)
            .unwrap_or_else(|| panic!("{code}: missing {key}"));
        assert_eq!(
            placeholders(text, setup),
            placeholders(english, setup),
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
    let root = Path::new("../locales");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut codes: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("app.lang").is_file())
        .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    // Preserve the existing combo box order. Only codes are persisted.
    codes.sort_by_key(|s| {
        (
            match s.as_str() {
                "ru" => 0,
                "en" => 1,
                _ => 2,
            },
            s.clone(),
        )
    });
    assert_eq!(codes.first().map(String::as_str), Some("ru"));
    let en = read(&root.join("en/app.lang"));
    let setup = read(&root.join("en/setup.isl"));
    let mut out = String::from("pub const LANGUAGES:&[(&str,&str)] = &[\n");
    let mut catalogs = vec![];
    for code in codes {
        let dir = root.join(&code);
        let strings = read(&dir.join("app.lang"));
        validate(&code, &strings, &en, false);
        validate(&code, &read(&dir.join("setup.isl")), &setup, true);
        writeln!(out, "({code:?},{:?}),", strings["@name"]).unwrap();
        catalogs.push(strings);
    }
    out.push_str("];\npub mod messages {\n");
    for key in en
        .keys()
        .filter(|k| !k.starts_with("FMT_") && k.as_str() != "@name")
    {
        let values: Vec<_> = catalogs.iter().map(|c| &c[key]).collect();
        writeln!(out, "pub const {key}:[&str;{}]={values:?};", values.len()).unwrap();
    }
    // Keep format! at the call site for compile-time type and argument checks.
    out.push_str("}\n#[macro_export]\nmacro_rules! local_format {\n");
    for key in en.keys().filter(|k| k.starts_with("FMT_")) {
        writeln!(
            out,
            "({key} $($args:tt)*) => {{ match $crate::i18n::language().index() {{"
        )
        .unwrap();
        for (index, catalog) in catalogs.iter().enumerate() {
            writeln!(out, "{index} => format!({:?} $($args)*),", catalog[key]).unwrap();
        }
        out.push_str("_ => unreachable!(), } };\n");
    }
    out.push_str("}\n");
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("catalogs.rs"),
        out,
    )
    .unwrap();
}
