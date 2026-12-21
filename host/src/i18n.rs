//! Embedded UI catalogs. The host and desktop share a process-local selection.
use std::sync::atomic::{AtomicUsize, Ordering};

include!(concat!(env!("OUT_DIR"), "/catalogs.rs"));

static CURRENT: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Language(usize);

impl Language {
    pub fn preferred(saved: Option<&str>, installer: impl FnOnce() -> Option<String>) -> Self {
        if let Some(lang) = saved.and_then(Self::from_code) {
            return lang;
        }
        let installed = installer();
        match installed.as_deref().or(saved) {
            Some(code) => Self::from_code(code).unwrap_or_else(|| Self::from_code("en").unwrap()),
            None => Self::default(),
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        LANGUAGES
            .iter()
            .position(|(tag, _)| tag.eq_ignore_ascii_case(code.trim()))
            .map(Self)
    }
    pub fn from_index(index: usize) -> Option<Self> {
        (index < LANGUAGES.len()).then_some(Self(index))
    }
    pub fn code(self) -> &'static str {
        LANGUAGES[self.0].0
    }
    pub fn index(self) -> usize {
        self.0
    }
}

pub fn language() -> Language {
    Language(CURRENT.load(Ordering::Relaxed))
}
pub fn set_language(lang: Language) {
    CURRENT.store(lang.index(), Ordering::Relaxed);
}

#[macro_export]
macro_rules! tr {
    ($key:ident $(,)?) => {
        $crate::i18n::messages::$key[$crate::i18n::language().index()]
    };
}

#[test]
fn language_codes_roundtrip() {
    for (i, (code, name)) in LANGUAGES.iter().enumerate() {
        assert!(!name.trim().is_empty());
        let lang = Language::from_index(i).unwrap();
        assert_eq!(Language::from_code(code), Some(lang));
        assert_eq!(lang.code(), *code);
    }
    assert_eq!(Language::from_code(" EN\n").unwrap().code(), "en");
    assert_eq!(Language::from_code("unknown"), None);
    assert_eq!(Language::from_index(usize::MAX), None);
}

#[test]
fn language_precedence_and_fallback() {
    assert_eq!(Language::preferred(Some("ru"), || panic!()).code(), "ru");
    assert_eq!(Language::preferred(None, || Some("en".into())).code(), "en");
    assert_eq!(
        Language::preferred(Some("unknown"), || Some("ru".into())).code(),
        "ru"
    );
    assert_eq!(Language::preferred(Some("unknown"), || None).code(), "en");
    assert_eq!(Language::preferred(None, || None).code(), "ru");
}
