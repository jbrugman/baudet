use baudet_i18n::{Key, Language, Texts};

static LANGUAGE_SLOT: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn in_language<T>(lang: Language, run: impl FnOnce() -> T) -> T {
    let _guard = LANGUAGE_SLOT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    Texts::set_language(lang);
    let out = run();
    Texts::set_language(Language::En);
    out
}

#[test]
fn an_unknown_language_field_reads_as_english() {
    assert_eq!(Language::default(), Language::En);
    for word in ["", "   ", "zz", "pools", "Nederlands"] {
        assert_eq!(Language::parse(word), Language::En, "{word} should fall back to en");
    }
}

#[test]
fn words_and_languages_map_to_each_other() {
    assert_eq!(Language::parse("nl"), Language::Nl);
    assert_eq!(Language::parse(" FR "), Language::Fr);
    assert_eq!(Language::parse("De"), Language::De);
    for lang in [Language::En, Language::Nl, Language::Fr, Language::De] {
        assert_eq!(Language::parse(lang.word()), lang, "{:?} <-> {:?}", lang, lang.word());
    }
}

#[test]
fn the_active_language_switches_without_a_restart() {
    in_language(Language::En, || {
        assert_eq!(Texts::get(Key::AddProjectButton), "Add project");
    });
    in_language(Language::Nl, || {
        assert_eq!(Texts::get(Key::AddProjectButton), "Project toevoegen");
    });
    in_language(Language::De, || {
        assert_eq!(Texts::get(Key::PermWrite), "Schreiben");
    });
}

#[test]
fn placeholders_are_positional() {
    in_language(Language::Nl, || {
        assert_eq!(Texts::fmt(Key::MessagesCount, &[&3u32]), "3 berichten");
        assert_eq!(Texts::fmt(Key::DiffTitle, &[&"baudet_rust".to_owned()]), "Git-wijzigingen voor baudet_rust");
    });
    in_language(Language::En, || {
        assert_eq!(Texts::fmt(Key::RunReviewPrompt, &[&"/tmp", &30u32]), "run this command in /tmp (timeout 30s)?");
    });
}

#[test]
fn an_unnamed_placeholder_stays_in_place() {
    in_language(Language::En, || {
        let out = Texts::fmt(Key::HttpFromBackend, &[&"500".to_owned()]);
        assert!(out.contains("{1}"), "{out}");
    });
}

#[test]
fn every_key_in_the_sample_has_text_in_all_four_languages() {
    let sample = [
        Key::SendButton,
        Key::TabSettings,
        Key::FolderPermissionsTitle,
        Key::FileTreeRefreshButton,
        Key::TipBaseUrl,
        Key::HelpBodyChat,
        Key::AboutBody,
        Key::McpStartupErrorsLabel,
    ];
    for lang in [Language::En, Language::Nl, Language::Fr, Language::De] {
        in_language(lang, || {
            for k in sample {
                assert!(!Texts::get(k).is_empty(), "{:?} {k:?} is empty", lang);
            }
        });
    }
}

#[test]
fn a_help_text_keeps_its_formatting() {
    in_language(Language::En, || {
        let help = Texts::get(Key::HelpBodyChat);
        assert!(help.starts_with("**Chat**\n\n"), "{}", &help[..20.min(help.len())]);
        assert!(Texts::get(Key::AboutBody).contains('\n'), "AboutBody should span several lines");
    });
}
