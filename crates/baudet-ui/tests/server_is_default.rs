use baudet_ui::{chosen_backend, Startup};

const SCRIPT_WORD: &str = "scripted player";

fn startup(demo: bool) -> Startup {
    Startup { demo, ..Startup::default() }
}

#[test]
fn a_window_picks_the_server_without_a_flag_and_the_script_with_demo() {
    let home = std::env::temp_dir().join(format!("baudet-server-default-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("an empty data folder to test against");
    std::env::set_var("BAUDET_HOME", &home);
    {
        let (_, notice) = chosen_backend(&startup(false));
        let reason = notice.unwrap_or_default();
        assert!(reason.contains(SCRIPT_WORD), "without a server the header must say the script answers: {reason:?}");

        let (_, notice) = chosen_backend(&startup(true));
        assert!(notice.is_none(), "--demo is not a fallback and has nothing to explain");

        let file = baudet_settings::SettingsFile::default_location();
        let mut settings = file.read().settings().clone();
        settings.base_url = "http://127.0.0.1:59999/v1".to_string();
        settings.model = Some("a-model".to_string());
        settings.protocol = Some("chat_completions".to_string());
        file.write(&settings).expect("a settings file to read back");
        let (backend, notice) = chosen_backend(&startup(false));
        assert!(
            !notice.unwrap_or_default().contains(SCRIPT_WORD),
            "with a dialect on disk no script may appear in the header"
        );

        let request = baudet_backend::SendRequest {
            turn_id: None,
            system: "test".to_string(),
            user_text: "check whether this is the transport".to_string(),
            history: Vec::new(),
            responses_input: None,
            previous_response_id: None,
            tools: None,
            image: None,
            max_output_tokens: Some(16),
            model: Some("a-model".to_string()),
            reasoning: None,
            store: None,
        };
        let stream = match backend.send(request) {
            Ok(mut handle) => {
                let mut so_far = Vec::new();
                while let Some(event) = handle.events().blocking_recv() {
                    let text = format!("{event:?}");
                    let ended = text.contains("TurnCompleted");
                    so_far.push(text);
                    if ended {
                        break;
                    }
                }
                so_far.concat()
            }
            Err(error) => error.to_string(),
        };
        assert!(
            !stream.contains("script") && !stream.contains("Script"),
            "with a dialect on disk no script may answer: {stream}"
        );
        assert!(
            stream.contains("59999")
                || stream.to_lowercase().contains("connect")
                || stream.contains("Failed")
                || stream.contains("incomplete_reason: Some"),
            "this turn should carry a network outcome, since nothing runs on that port: {stream}"
        );
    }
    let _ = std::fs::remove_dir_all(&home);
    std::env::remove_var("BAUDET_HOME");
}
