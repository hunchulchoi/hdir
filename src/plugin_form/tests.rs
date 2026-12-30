use super::*;

fn field(name: &str, lines: u16, choices: &[&str], required: bool) -> Field {
    let choices: Vec<String> = choices.iter().map(|c| c.to_string()).collect();
    Field {
        name: name.into(),
        label: name.into(),
        lines,
        default: choices.first().cloned().unwrap_or_default(),
        choices,
        required,
    }
}

fn request() -> Vec<Field> {
    vec![
        field("method", 1, &["GET", "POST", "PUT", "DELETE"], false),
        field("url", 1, &[], true),
        field("headers", 4, &[], false),
        field("body", 6, &[], false),
    ]
}

fn form() -> PluginForm {
    PluginForm::new("HTTP: 새 요청".into(), request(), &[], 0)
}

/// Each key a second after the other.
fn press(f: &mut PluginForm, code: KeyCode) -> Event {
    let now = f.last_ms + 1000;
    f.key(code.into(), now)
}

fn typed(f: &mut PluginForm, text: &str) {
    for c in text.chars() {
        let code = if c == '\n' {
            KeyCode::Enter
        } else {
            KeyCode::Char(c)
        };
        assert_eq!(press(f, code), Event::None);
    }
}

#[test]
fn an_address_and_two_enters_are_enough() {
    let mut f = form();
    typed(&mut f, "http://a/b?q=1");
    assert_eq!(press(&mut f, KeyCode::Enter), Event::None);
    assert!(f.on_button());
    assert_eq!(press(&mut f, KeyCode::Enter), Event::Run);
    assert_eq!(f.answers(), ["GET", "http://a/b?q=1", "", ""]);
}

#[test]
fn every_field_is_reached_and_a_text_keeps_its_lines() {
    let mut f = form();
    press(&mut f, KeyCode::BackTab);
    typed(&mut f, "p");
    assert_eq!(f.answers()[0], "POST");
    // the next that begins so
    typed(&mut f, "P");
    assert_eq!(f.answers()[0], "PUT");
    typed(&mut f, "x");
    press(&mut f, KeyCode::Left);
    assert_eq!(f.answers()[0], "POST");
    // Enter goes on from a choice
    typed(&mut f, "\nhttp://a");
    press(&mut f, KeyCode::Tab);
    typed(&mut f, "A: 1\nB: 2");
    press(&mut f, KeyCode::Down);
    typed(&mut f, "{\n  \"이름\": 1\n}");
    press(&mut f, KeyCode::Tab);
    assert_eq!(press(&mut f, KeyCode::Enter), Event::Run);
    let want = ["POST", "http://a", "A: 1\nB: 2", "{\n  \"이름\": 1\n}"];
    assert_eq!(f.answers(), want);
    // up from the button is the last field, and on to the first
    for _ in 0..7 {
        press(&mut f, KeyCode::Up);
    }
    press(&mut f, KeyCode::Right);
    assert_eq!(f.answers()[0], "PUT");
}

#[test]
fn a_choice_goes_around_at_its_ends() {
    let mut f = form();
    press(&mut f, KeyCode::BackTab);
    press(&mut f, KeyCode::Left);
    assert_eq!(f.answers()[0], "DELETE");
    press(&mut f, KeyCode::Char(' '));
    assert_eq!(f.answers()[0], "GET");
    press(&mut f, KeyCode::End);
    press(&mut f, KeyCode::Home);
    assert_eq!(f.answers()[0], "GET");
    f.key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL), 0);
    assert_eq!(f.answers()[0], "GET");
}

#[test]
fn what_is_required_and_empty_does_not_run_and_gets_the_cursor() {
    let mut f = form();
    typed(&mut f, "  ");
    for _ in 0..3 {
        press(&mut f, KeyCode::Tab);
    }
    assert!(f.on_button());
    assert_eq!(press(&mut f, KeyCode::Enter), Event::None);
    assert_eq!(f.at, 1);
    assert!(f.error.as_ref().is_some_and(|e| e.contains("url")));
    // moving about does not take the reason away, a letter does
    press(&mut f, KeyCode::Tab);
    press(&mut f, KeyCode::BackTab);
    assert!(f.error.is_some());
    typed(&mut f, "h");
    assert!(f.error.is_none());
}

/// What is pasted comes as keys, and Enter that is held repeats.
#[test]
fn keys_that_come_at_once_press_no_button() {
    let mut f = form();
    for code in [KeyCode::Char('a'), KeyCode::Enter, KeyCode::Enter] {
        assert_eq!(f.key(code.into(), 5000), Event::None);
    }
    assert!(f.on_button());
    let mut held = KeyEvent::from(KeyCode::Enter);
    held.kind = KeyEventKind::Repeat;
    assert_eq!(f.key(held, 9000), Event::None);
    assert_eq!(press(&mut f, KeyCode::Enter), Event::Run);
}

#[test]
fn escape_and_cancel_close_and_the_text_comes_back() {
    let mut f = form();
    assert!(f.typed().is_empty(), "nothing to keep");
    typed(&mut f, "http://a");
    press(&mut f, KeyCode::Tab);
    typed(&mut f, "A: 1\n");
    assert_eq!(press(&mut f, KeyCode::Esc), Event::Cancel);
    let kept = f.typed();
    let mut again = PluginForm::new("t".into(), request(), &kept, 0);
    assert_eq!(again.answers(), f.answers());
    // to the end of what is there
    typed(&mut again, "/b");
    assert_eq!(again.answers()[1], "http://a/b");
    press(&mut again, KeyCode::Enter);
    press(&mut again, KeyCode::Right);
    assert_eq!(press(&mut again, KeyCode::Enter), Event::Cancel);
    // a plugin that has other fields now takes what fits them
    let mut other = request();
    other[0].choices.truncate(1);
    other.remove(2);
    let kept = [("method", "PUT"), ("url", "u"), ("headers", "h")];
    let kept = kept.map(|(n, a)| (n.to_string(), a.to_string()));
    let f = PluginForm::new("t".into(), other, &kept, 0);
    assert_eq!(f.answers(), ["GET", "u", ""]);
}

#[test]
fn controls_get_into_no_field_and_a_pasted_tab_is_blanks() {
    let mut f = form();
    for _ in 0..2 {
        for c in ['\x07', '\x1b', '\0', '\u{9b}', 'a'] {
            press(&mut f, KeyCode::Char(c));
        }
        f.pasted_tab(0);
        press(&mut f, KeyCode::Tab);
    }
    assert_eq!(f.answers()[1..3], ["a ", "a    "]);
    let mut f = form();
    f.at = 0;
    f.pasted_tab(0);
    assert_eq!(f.at, 0);
}

#[test]
fn a_paste_goes_in_whole_where_the_cursor_is() {
    let mut f = form();
    typed(&mut f, "[]");
    press(&mut f, KeyCode::Left);
    f.paste("http://한글\r\n", 5000);
    typed(&mut f, "!");
    assert_eq!(f.answers()[1], "[http://한글!]");
    // Enter right after it is not a yes
    f.at = f.run_button();
    f.paste("x", 9000);
    assert!(f.error.is_some(), "a button takes no text");
    assert_eq!(f.key(KeyCode::Enter.into(), 9000), Event::None);
    f.at = 3;
    typed(&mut f, "{}");
    press(&mut f, KeyCode::Left);
    f.paste("\r\n\t\"a\": 1\r\n\x1b", 20_000);
    assert_eq!(f.answers()[3], "{\n    \"a\": 1\n}");
    assert!(f.error.is_none());
    f.paste(&"x".repeat(MOST), 30_000);
    assert_eq!(f.answers()[3], "{\n    \"a\": 1\n}", "all or nothing");
    assert!(f.error.is_some());
    f.at = 0;
    f.paste("POST", 40_000);
    assert_eq!(f.answers()[0], "GET");
}

#[test]
fn there_is_an_end_to_the_text_of_all_fields() {
    let long = "x".repeat(MOST - 1);
    let kept = [("body".to_string(), long)];
    let mut f = PluginForm::new("t".into(), request(), &kept, 0);
    typed(&mut f, "h");
    assert!(f.error.is_none());
    typed(&mut f, "t");
    assert!(f.error.is_some());
    assert_eq!(f.answers()[1], "h");
    // the choice counts when it is to run: it comes back with the reason
    press(&mut f, KeyCode::Enter);
    assert_eq!(press(&mut f, KeyCode::Enter), Event::None);
    assert!(f.error.is_some());
}

fn drawn(f: &mut PluginForm, w: u16, h: u16) -> String {
    let theme = crate::theme::builtin("mdir").unwrap();
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
    t.draw(|frame| render(frame, f, &theme)).unwrap();
    let buf = t.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let s = buf[(x, y)].symbol();
            out.push_str(s);
            x += if s.width() > 1 { 2 } else { 1 };
        }
        out.push('\n');
    }
    out
}

#[test]
fn the_form_is_drawn_with_every_field_and_both_buttons() {
    let mut f = form();
    f.fields[1].label = "주소".into();
    f.error = Some("BEGIN 이유".into());
    typed(&mut f, "http://a");
    f.error = Some("BEGIN 이유".into());
    crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
        let shown = drawn(&mut f, 80, 24);
        for want in [
            "HTTP: 새 요청",
            "method │ < GET >",
            ">주소   │ http://a",
            "headers",
            "body",
            "BEGIN 이유",
            "[ 실행 ]",
            "[ 취소 ]",
            "Enter 실행 버튼으로",
        ] {
            assert!(shown.contains(want), "{want}\n{shown}");
        }
        // 4 and 6 rows of text
        assert_eq!(shown.matches("│ │").count(), 10, "{shown}");
        press(&mut f, KeyCode::Tab);
        assert!(drawn(&mut f, 80, 24).contains("Enter 줄바꿈"));
    });
}

#[test]
fn a_low_screen_takes_rows_from_the_texts_and_keeps_the_field_in_view() {
    let mut f = form();
    crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
        let shown = drawn(&mut f, 80, 12);
        assert!(shown.contains("[ 실행 ]") && shown.contains("method"));
        assert_eq!(shown.matches("│ │").count(), 5, "{shown}");
        // too low for all of it
        assert!(drawn(&mut f, 80, 5).contains(">url"));
        f.at = f.run_button();
        assert!(drawn(&mut f, 80, 5).contains("[ 실행 ]"));
    });
    for error in [None, Some("주소: 틀림".to_string())] {
        f.error = error;
        for (w, h) in [(20, 5), (1, 1), (40, 3), (3, 30)] {
            for at in 0..6 {
                f.at = at;
                drawn(&mut f, w, h);
            }
        }
    }
    assert_eq!(fit(vec![4, 6], 7, 30), [4, 6]);
    assert_eq!(fit(vec![4, 6], 7, 15), [4, 4]);
    assert_eq!(fit(vec![4, 6], 7, 2), [1, 1]);
}
