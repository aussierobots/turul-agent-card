//! TUI rendering contract, driven through `ratatui::backend::TestBackend`.
//! Every tree comes from a real `load` of a fixture; states that need a served response are
//! client values pushed onto the loaded tree's public `children` and `warnings`.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use turul_ai_catalog::json::Json;
use turul_ai_catalog::model::ArtifactSource;
use turul_ai_catalog::resolve;
use turul_ai_catalog_client::{
    Child, DisplayText, FetchPolicy, LoadWarning, Nested, ResolvedCatalog, SkipReason, Source, load,
};
use turul_ai_catalog_tui::{Action, Integrity, Opened, Signature, ViewState, render};

const WIDTH: u16 = 220;
const HEIGHT: u16 = 80;

fn load_with(name: &str, policy: &FetchPolicy) -> ResolvedCatalog {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
        .iter()
        .collect();
    load(&Source::File(path), policy).expect("fixture loads")
}

fn load_fixture(name: &str) -> ResolvedCatalog {
    load_with(name, &FetchPolicy::default())
}

/// Every buffer cell symbol, row by row.
fn draw(cat: &ResolvedCatalog, state: &ViewState) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
    terminal.draw(|f| render(cat, state, f)).unwrap();
    let buf = terminal.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

fn text(lines: &[String]) -> String {
    lines.join("\n")
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press(state: &mut ViewState, cat: &ResolvedCatalog, code: KeyCode, n: usize) {
    for _ in 0..n {
        state.on_key(key(code), cat);
    }
}

fn select(cat: &ResolvedCatalog, index: usize) -> ViewState {
    let mut s = ViewState::new();
    press(&mut s, cat, KeyCode::Down, index);
    s
}

fn data_text(cat: &ResolvedCatalog, index: usize) -> String {
    match &cat.document.entries[index].source {
        ArtifactSource::Data(j) => String::from_utf8(j.to_canonical_vec().unwrap()).unwrap(),
        _ => panic!("entry {index} has no data"),
    }
}

fn line_with<'a>(lines: &'a [String], needle: &str) -> &'a str {
    lines
        .iter()
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no line contains {needle:?}"))
}

fn no_control_cell(lines: &[String]) {
    for l in lines {
        for c in l.chars() {
            assert!(
                !c.is_control(),
                "control character U+{:04X} in buffer",
                c as u32
            );
        }
    }
}

// #catalog-entry (displayName, "render it as given"), bounded by #embedded-content-safety.
// Each row equals DisplayText of the resolved display name.
#[test]
fn each_row_shows_the_resolved_display_name_as_display_text() {
    let cat = load_fixture("ai-catalog.json");
    let lines = draw(&cat, &ViewState::new());
    assert_eq!(cat.rows.len(), 3);
    for (i, row) in cat.rows.iter().enumerate() {
        let name = resolve::display_name(&cat.document.entries[i], None);
        assert_eq!(row.name, name);
        let shown = DisplayText::new(name);
        line_with(&lines, shown.as_str());
    }
}

// #embedded-content-safety: untrusted input. No control character reaches any cell.
#[test]
fn no_control_character_reaches_the_buffer() {
    let cat = load_fixture("control-characters.json");
    let entry = &cat.document.entries[0];
    let lines = draw(&cat, &ViewState::new());
    no_control_cell(&lines);
    let all = text(&lines);
    assert!(all.contains('\u{FFFD}'));
    let expect = [
        DisplayText::new(entry.display_name.as_deref().unwrap()),
        DisplayText::new(entry.description.as_deref().unwrap()),
        DisplayText::new(entry.identifier.as_str()),
        DisplayText::new("https://example.com/a\u{1b}b"),
        DisplayText::new(&cat.document.host.as_ref().unwrap().display_name),
    ];
    for e in &expect {
        assert!(all.contains(e.as_str()), "missing {:?}", e.as_str());
    }
    // A diagnostic pointer built from an `extensions` key holding ESC.
    assert!(all.contains("\u{FFFD}[2J"));

    let data = load_fixture("control-characters-data.json");
    let lines = draw(&data, &ViewState::new());
    no_control_cell(&lines);
    let shown = DisplayText::new(&data_text(&data, 0));
    line_with(&lines, shown.as_str());
}

// #embedded-content-safety: script-capable content MUST be sandboxed.
#[test]
fn script_capable_data_is_shown_as_inert_text() {
    let cat = load_fixture("script-data.json");
    let lines = draw(&cat, &ViewState::new());
    no_control_cell(&lines);
    for l in &lines {
        assert!(!l.contains('\u{1b}') && !l.contains('\u{7}'));
    }
    let shown = DisplayText::new(&data_text(&cat, 0));
    assert!(shown.as_str().contains("<script>alert(1)</script>"));
    line_with(&lines, shown.as_str());
}

// #embedded-content-safety: "MUST NOT be executed". `type` never selects a renderer.
#[test]
fn data_is_shown_only_as_display_text_of_its_canonical_json() {
    let cat = load_fixture("data-values.json");
    assert_eq!(cat.document.entries.len(), 8);
    for i in 0..4 {
        let expected = DisplayText::new(&data_text(&cat, i));
        assert_eq!(expected.as_str(), data_text(&cat, i + 4));
        for index in [i, i + 4] {
            let lines = draw(&cat, &select(&cat, index));
            line_with(&lines, expected.as_str());
        }
    }
    // The canonical forms themselves.
    assert_eq!(data_text(&cat, 0), r#"{"k":"v1"}"#);
    assert_eq!(data_text(&cat, 1), r#"["a1","b2"]"#);
    assert_eq!(data_text(&cat, 2), r#""s3""#);
    assert_eq!(data_text(&cat, 3), "4242");
}

// #embedded-content-safety; a value the canonical writer refuses is named, not shown.
#[test]
fn data_that_cannot_be_canonicalised_is_named_not_shown() {
    let cat = load_fixture("not-ijson-data.json");
    let ArtifactSource::Data(j) = &cat.document.entries[0].source else {
        panic!("data entry")
    };
    let err = Json::to_canonical_vec(j).unwrap_err();
    let turul_ai_catalog::canonical::CanonicalError::NotIJson { pointer } = err else {
        panic!("NotIJson")
    };
    let lines = draw(&cat, &ViewState::new());
    let want = format!(
        "data not shown: not I-JSON at {}",
        DisplayText::new(&pointer.to_string())
    );
    line_with(&lines, &want);
    let all = text(&lines);
    assert!(!all.contains("visible-secret"));
    assert!(!all.contains('\u{FDD0}'));
}

// #verification-result: "Failure MUST NOT be treated as a verified endorsement".
// Only the count is shown, labelled; no signer, profile or signature content.
#[test]
fn trust_manifests_are_shown_as_not_verified() {
    let cat = load_fixture("ai-catalog.json");
    let label = "trust manifests (not verified)";
    for (index, count) in [(0usize, '1'), (1, '0')] {
        let lines = draw(&cat, &select(&cat, index));
        let l = line_with(&lines, label);
        assert!(l[l.find(label).unwrap() + label.len()..].contains(count));
        let all = text(&lines);
        for forbidden in ["SOC2", "did-web-v1", "detached-jws", "eyJhbGci", "signer"] {
            assert!(!all.contains(forbidden), "{forbidden} shown");
        }
        for l in lines.iter().filter(|l| l.contains("verified")) {
            assert!(l.contains("not verified"), "{l}");
        }
    }
}

fn skipped_line<'a>(lines: &'a [String], reason: &str, url: &str) -> &'a str {
    let url = DisplayText::new(url);
    lines
        .iter()
        .find(|l| l.to_lowercase().contains(reason) && l.contains(url.as_str()))
        .unwrap_or_else(|| panic!("no line with {reason} and {url}"))
}

// #nested-catalog-depth-and-circular-references: a skipped child is shown with reason and url.
#[test]
fn skipped_children_are_shown_with_their_reason() {
    let mut cat = load_fixture("skipped-offline.json");
    let kinds: Vec<_> = cat
        .children
        .iter()
        .map(|n| match &n.child {
            Child::Skipped { url, reason } => (url.clone(), reason.clone()),
            _ => panic!("skipped"),
        })
        .collect();
    assert!(matches!(kinds[0].1, SkipReason::Unresolvable));
    assert!(matches!(kinds[1].1, SkipReason::Fetch(_)));
    cat.children.push(Nested {
        entry: 0,
        child: Child::Skipped {
            url: "https://example.com/deep.json".into(),
            reason: SkipReason::Depth,
        },
    });
    cat.children.push(Nested {
        entry: 1,
        child: Child::Skipped {
            url: "https://example.com/again.json".into(),
            reason: SkipReason::Cycle,
        },
    });
    let lines = draw(&cat, &ViewState::new());
    skipped_line(&lines, "unresolvable", "relative.json");
    let SkipReason::Fetch(e) = &kinds[1].1 else {
        unreachable!()
    };
    let l = skipped_line(&lines, "fetch", &kinds[1].0);
    let _ = l;
    line_with(&lines, DisplayText::new(&e.to_string()).as_str());
    skipped_line(&lines, "depth", "https://example.com/deep.json");
    skipped_line(&lines, "cycle", "https://example.com/again.json");

    let mut policy = FetchPolicy::default();
    policy.max_requests = 0;
    let b = load_with("budget.json", &policy);
    let Child::Skipped { url, reason } = &b.children[0].child else {
        panic!("skipped")
    };
    assert!(matches!(reason, SkipReason::Budget));
    skipped_line(&draw(&b, &ViewState::new()), "budget", url);
}

// #safe-fetching: every LoadWarning is shown with `warning`, its code and its Display.
#[test]
fn load_warnings_are_shown_with_code_and_message() {
    let mut policy = FetchPolicy::default();
    policy.max_requests = 0;
    let cat = load_with("budget.json", &policy);
    assert_eq!(cat.warnings.len(), 1);
    let msg = cat.warnings[0].to_string();
    assert!(msg.contains('0') && msg.contains('1'));
    let lines = draw(&cat, &ViewState::new());
    let l = lines
        .iter()
        .find(|l| l.contains("request-budget"))
        .expect("request-budget line");
    assert!(l.contains("warning"));
    assert!(l.contains(&DisplayText::new(&msg).to_string()));

    let mut cat = load_fixture("diagnostics.json");
    cat.warnings.push(LoadWarning::MediaTypeGeneric);
    let lines = draw(&cat, &ViewState::new());
    let w = lines
        .iter()
        .position(|l| l.contains("media-type-generic"))
        .expect("media-type-generic line");
    assert!(lines[w].contains("warning"));
    let d = lines
        .iter()
        .position(|l| l.contains("identifier-empty"))
        .expect("diagnostic line");
    assert!(w < d, "warnings precede diagnostics");
}

// #validation / #producer-behavior: diagnostics show severity, code and JSON Pointer, and
// the node's Conformance.
#[test]
fn diagnostics_are_shown_with_severity_code_and_pointer() {
    let cat = load_fixture("diagnostics.json");
    let lines = draw(&cat, &ViewState::new());
    let e = line_with(&lines, "identifier-empty");
    assert!(e.contains("/entries/0/identifier"));
    assert!(e.to_lowercase().contains("error"));
    let w = line_with(&lines, "logo-url-not-data-uri");
    assert!(w.contains("/host/logoUrl"));
    assert!(w.to_lowercase().contains("warning"));
    assert!(text(&lines).to_lowercase().contains("conformance"));

    let ok = load_fixture("ai-catalog.json");
    let all = text(&draw(&ok, &ViewState::new())).to_lowercase();
    assert!(all.contains("conformance") && all.contains("discoverable"));
}

// Keys: Up/Down and k/j move within bounds. The detail pane shows the selected entry.
#[test]
fn selection_moves_with_arrow_and_vi_keys_and_stays_in_bounds() {
    let cat = load_fixture("ai-catalog.json");
    let desc = |i: usize| cat.document.entries[i].description.clone().unwrap();
    let shows = |s: &ViewState, i: usize| text(&draw(&cat, s)).contains(&desc(i));
    let only = |s: &ViewState, i: usize| (0..3).all(|j| shows(s, j) == (j == i));

    let mut s = ViewState::new();
    assert!(only(&s, 0));
    press(&mut s, &cat, KeyCode::Up, 3);
    assert!(only(&s, 0), "Up at the first entry stays");
    press(&mut s, &cat, KeyCode::Char('k'), 3);
    assert!(only(&s, 0), "k at the first entry stays");
    assert!(matches!(
        s.on_key(key(KeyCode::Down), &cat),
        Action::Continue
    ));
    assert!(only(&s, 1));
    press(&mut s, &cat, KeyCode::Char('j'), 1);
    assert!(only(&s, 2));
    press(&mut s, &cat, KeyCode::Down, 10);
    assert!(only(&s, 2), "Down at the last entry stays");
    press(&mut s, &cat, KeyCode::Char('j'), 10);
    assert!(only(&s, 2), "j at the last entry stays");
    press(&mut s, &cat, KeyCode::Char('k'), 1);
    assert!(only(&s, 1));
    press(&mut s, &cat, KeyCode::Up, 1);
    assert!(only(&s, 0));

    // Any other key gives Continue and changes nothing.
    let before = draw(&cat, &s);
    for code in [
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Tab,
        KeyCode::Char('x'),
        KeyCode::Char('Q'),
        KeyCode::F(1),
    ] {
        assert!(
            matches!(s.on_key(key(code), &cat), Action::Continue),
            "{code:?}"
        );
    }
    assert!(matches!(
        s.on_key(
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
            &cat
        ),
        Action::Continue
    ));
    assert_eq!(draw(&cat, &s), before);
}

#[test]
fn quit_keys_end_the_session() {
    let cat = load_fixture("ai-catalog.json");
    let mut s = ViewState::new();
    assert!(matches!(
        s.on_key(key(KeyCode::Char('q')), &cat),
        Action::Quit
    ));
    assert!(matches!(s.on_key(key(KeyCode::Esc), &cat), Action::Quit));
    assert!(matches!(
        s.on_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &cat
        ),
        Action::Quit
    ));
}

fn artifact(body: &[u8], integrity: Integrity) -> Opened {
    signed(body, integrity, Signature::Unsigned)
}

fn signed(body: &[u8], integrity: Integrity, signature: Signature) -> Opened {
    Opened::Artifact {
        body: body.to_vec(),
        integrity,
        signature,
    }
}

fn endorsed(publisher: bool) -> Signature {
    Signature::Endorsed {
        signer: "did:web:example.com".into(),
        publisher,
    }
}

// Enter asks the session to open the selected entry; the selection names the entry it opens.
#[test]
fn enter_opens_the_selected_entry() {
    let cat = load_fixture("ai-catalog.json");
    for i in 0..3 {
        let mut s = select(&cat, i);
        assert!(matches!(s.on_key(key(KeyCode::Enter), &cat), Action::Open));
        let (node, row) = s.selected(&cat).expect("an entry is selected");
        assert_eq!(row.index, i);
        assert!(std::ptr::eq(node, &cat));
    }
}

// The selection walks nested catalogs in the order the list draws them.
#[test]
fn selection_reaches_rows_of_nested_catalogs() {
    let mut cat = load_fixture("ai-catalog.json");
    let child = load_fixture("data-values.json");
    let outer = cat.rows.len();
    cat.children.push(Nested {
        entry: 0,
        child: Child::Catalog(Box::new(child)),
    });
    let s = select(&cat, outer);
    let (node, row) = s.selected(&cat).expect("the nested row is selected");
    assert!(!std::ptr::eq(node, &cat));
    assert_eq!(row.index, 0);
}

// #embedded-content-safety: the retrieved artifact is untrusted text, shown line by line
// through DisplayText, never interpreted.
#[test]
fn an_opened_artifact_is_shown_as_display_text() {
    let cat = load_fixture("ai-catalog.json");
    let mut s = ViewState::new();
    s.show(artifact(
        b"{\"name\":\"card\x1b]52;c;eA==\x07\"}\nsecond line\r\n<script>x</script>",
        Integrity::Matches,
    ));
    let lines = draw(&cat, &s);
    no_control_cell(&lines);
    let all = text(&lines);
    assert!(all.contains("digest matches (source not authenticated)"));
    assert!(all.contains(cat.document.entries[0].identifier.as_str()));
    assert!(all.contains("card\u{FFFD}]52;c;eA==\u{FFFD}"));
    assert!(all.contains("second line"));
    assert!(all.contains("<script>x</script>"));
    let desc = cat.document.entries[0].description.clone().unwrap();
    assert!(
        !all.contains(&desc),
        "the list is replaced while an artifact is shown"
    );
}

// #verification-result: "Failure MUST NOT be treated as a verified endorsement. Consumers MAY
// retain or display unverified content."
#[test]
fn an_artifact_that_fails_or_skips_the_digest_check_is_never_shown_as_matching() {
    let cat = load_fixture("ai-catalog.json");
    for (integrity, label) in [
        (
            Integrity::Failed("digest mismatch: expected sha256:aa, got sha256:bb".into()),
            "digest check failed: digest mismatch: expected sha256:aa, got sha256:bb",
        ),
        (
            Integrity::Unchecked("entry has no digest".into()),
            "digest not checked: entry has no digest",
        ),
    ] {
        let mut s = ViewState::new();
        s.show(artifact(b"body text", integrity));
        let all = text(&draw(&cat, &s));
        assert!(all.contains(label), "{label}");
        assert!(all.contains("body text"));
        assert!(!all.contains("digest matches"));
    }
}

#[test]
fn an_artifact_that_could_not_be_retrieved_is_named_not_shown() {
    let cat = load_fixture("ai-catalog.json");
    let mut s = ViewState::new();
    s.show(Opened::Failed(
        "artifact response status 404\u{1b}[2J".into(),
    ));
    let lines = draw(&cat, &s);
    no_control_cell(&lines);
    assert!(text(&lines).contains("not opened: artifact response status 404\u{FFFD}[2J"));
}

// Esc returns from the artifact to the list as it was; q and Ctrl-C still quit.
#[test]
fn esc_returns_from_an_artifact_to_the_list() {
    let cat = load_fixture("ai-catalog.json");
    let mut s = select(&cat, 1);
    let list = draw(&cat, &s);
    // #resolving-an-artifact-s-display-name: the opened artifact names, describes and versions
    // itself differently, and none of it reaches the list or the entry pane.
    s.show(artifact(
        br#"{"name":"opened-name","description":"opened-description","version":"9.9.9"}"#,
        Integrity::Matches,
    ));
    assert_ne!(draw(&cat, &s), list);
    assert!(matches!(
        s.on_key(key(KeyCode::Esc), &cat),
        Action::Continue
    ));
    assert_eq!(draw(&cat, &s), list);

    s.show(artifact(b"body", Integrity::Matches));
    assert!(matches!(
        s.on_key(key(KeyCode::Char('q')), &cat),
        Action::Quit
    ));
    assert!(matches!(
        s.on_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &cat
        ),
        Action::Quit
    ));
}

// While an artifact is shown, Up/Down and k/j scroll it within bounds and leave the selection.
#[test]
fn keys_scroll_an_opened_artifact() {
    let cat = load_fixture("ai-catalog.json");
    let body: String = (0..200).map(|i| format!("line-{i:03}\n")).collect();
    let mut s = ViewState::new();
    s.show(artifact(body.as_bytes(), Integrity::Matches));
    assert!(text(&draw(&cat, &s)).contains("line-000"));
    press(&mut s, &cat, KeyCode::Down, 5);
    press(&mut s, &cat, KeyCode::Char('j'), 5);
    let all = text(&draw(&cat, &s));
    assert!(!all.contains("line-009") && all.contains("line-010"));
    press(&mut s, &cat, KeyCode::Up, 3);
    press(&mut s, &cat, KeyCode::Char('k'), 2);
    assert!(text(&draw(&cat, &s)).contains("line-005"));
    press(&mut s, &cat, KeyCode::Down, 1000);
    assert!(text(&draw(&cat, &s)).contains("line-199"));
    press(&mut s, &cat, KeyCode::Up, 1000);
    assert!(text(&draw(&cat, &s)).contains("line-000"));
    assert!(matches!(
        s.on_key(key(KeyCode::Enter), &cat),
        Action::Continue
    ));
    s.on_key(key(KeyCode::Esc), &cat);
    assert_eq!(s.selected(&cat).map(|(_, r)| r.index), Some(0));
}

// A JSON artifact is drawn indented, one member or element per line.
#[test]
fn a_json_artifact_is_formatted_one_member_per_line() {
    let cat = load_fixture("ai-catalog.json");
    let mut s = ViewState::new();
    s.show(artifact(
        br#"{"name":"card","skills":[{"id":"a"},1.50,true,null],"empty":{},"none":[]}"#,
        Integrity::Matches,
    ));
    let lines = draw(&cat, &s);
    // Members by name, so `empty` precedes `name`, `none` and `skills` whatever the input order.
    let mut after = 0;
    for expected in [
        r#"  "empty": {},"#,
        r#"  "name": "card","#,
        r#"  "none": [],"#,
        r#"  "skills": ["#,
        r#"    {"#,
        r#"      "id": "a""#,
        r#"    },"#,
        r#"    1.50,"#,
        r#"    true,"#,
        r#"    null"#,
        r#"  ]"#,
    ] {
        let at = lines
            .iter()
            .skip(after)
            .position(|l| {
                l.contains(&format!("│{expected}"))
                    && l.trim_end()
                        .trim_end_matches('│')
                        .trim_end()
                        .ends_with(expected)
            })
            .unwrap_or_else(|| panic!("missing {expected:?} after line {after}"));
        after += at + 1;
    }
}

// A string value of 120 characters is drawn in full; one of 121 is shortened. Member names are
// never shortened.
#[test]
fn strings_over_120_characters_are_shortened() {
    let cat = load_fixture("ai-catalog.json");
    let name = "n".repeat(130);
    let full = "a".repeat(120);
    let over = "b".repeat(121);
    let body = format!(r#"{{"full":"{full}","over":"{over}","{name}":1}}"#);
    let mut s = ViewState::new();
    s.show(artifact(body.as_bytes(), Integrity::Matches));
    let all = text(&draw(&cat, &s));
    assert!(all.contains(&format!("\"{full}\"")));
    assert!(all.contains(&format!(
        "\"{}…\" (121 characters; r shows all)",
        "b".repeat(60)
    )));
    assert!(!all.contains(&"b".repeat(61)));
    assert!(all.contains(&format!("\"{name}\": 1")));
}

// A long string is shortened with its length named; r shows the exact text, and r again the
// formatted view.
#[test]
fn long_strings_are_shortened_and_r_shows_the_exact_text() {
    let cat = load_fixture("ai-catalog.json");
    let icon = "A".repeat(500);
    let body = format!(r#"{{"icon":"data:image/svg+xml;base64,{icon}"}}"#);
    let mut s = ViewState::new();
    s.show(artifact(body.as_bytes(), Integrity::Matches));
    let all = text(&draw(&cat, &s));
    assert!(all.contains(&format!(
        "\"data:image/svg+xml;base64,{}…\" (526 characters; r shows all)",
        "A".repeat(34)
    )));
    assert!(!all.contains(&"A".repeat(100)));

    assert!(matches!(
        s.on_key(key(KeyCode::Char('r')), &cat),
        Action::Continue
    ));
    let exact: String = draw(&cat, &s)
        .iter()
        .map(|l| l.trim_matches(|c| c == '│' || c == ' '))
        .collect();
    assert!(exact.contains(&body), "the exact text, wrapped");
    assert!(text(&draw(&cat, &s)).contains("exact text"));

    // Scrolled down, r returns to the top of the other view.
    press(&mut s, &cat, KeyCode::Down, 2);
    s.on_key(key(KeyCode::Char('r')), &cat);
    let formatted = draw(&cat, &s);
    assert!(text(&formatted).contains("(526 characters; r shows all)"));
    assert!(
        formatted
            .iter()
            .any(|l| l.trim_end().trim_end_matches('│').trim_end() == "│{")
    );
}

// #embedded-content-safety: member names and strings in the formatted view are DisplayText,
// with quotes and backslashes escaped as JSON writes them.
#[test]
fn formatted_json_is_display_text() {
    let cat = load_fixture("ai-catalog.json");
    let mut s = ViewState::new();
    s.show(artifact(
        br#"{"k\u001b]52;c;eA==\u0007":"v\"q\\b\u001b[2J"}"#,
        Integrity::Matches,
    ));
    let lines = draw(&cat, &s);
    no_control_cell(&lines);
    assert!(text(&lines).contains(r#""k�]52;c;eA==�": "v\"q\\b�[2J""#));
}

// A body that is not JSON is drawn as its text in both views.
#[test]
fn a_body_that_is_not_json_is_drawn_as_text() {
    let cat = load_fixture("ai-catalog.json");
    let mut s = ViewState::new();
    s.show(artifact(b"# Skill\n\nnot json", Integrity::Matches));
    let formatted = draw(&cat, &s);
    assert!(text(&formatted).contains("# Skill"));
    assert!(text(&formatted).contains("not json"));
    s.on_key(key(KeyCode::Char('r')), &cat);
    assert!(text(&draw(&cat, &s)).contains("not json"));
}

// #level-3-trusted-catalog: an accepted signature that covers the entry release, over bytes that
// match the digest, names its signer, and the digest line drops "source not authenticated".
#[test]
fn a_signed_artifact_names_its_signer() {
    let cat = load_fixture("ai-catalog.json");
    let mut s = ViewState::new();
    s.show(signed(b"{}", Integrity::Matches, endorsed(true)));
    let all = text(&draw(&cat, &s));
    assert!(all.contains("signed by did:web:example.com, the entry's publisher"));
    assert!(!all.contains("source not authenticated"));

    s.show(signed(b"{}", Integrity::Matches, endorsed(false)));
    assert!(
        text(&draw(&cat, &s)).contains("signed by did:web:example.com, not the entry's publisher")
    );
}

// #verification-result: "Failure MUST NOT be treated as a verified endorsement." A signature is
// never shown as relied on for bytes that do not match the digest it covers.
#[test]
fn a_signature_is_not_relied_on_for_bytes_that_do_not_match() {
    let cat = load_fixture("ai-catalog.json");
    for integrity in [
        Integrity::Failed("digest mismatch".into()),
        Integrity::Unchecked("entry has no digest".into()),
    ] {
        let mut s = ViewState::new();
        s.show(signed(b"{}", integrity, endorsed(true)));
        let all = text(&draw(&cat, &s));
        assert!(!all.contains("signed by"), "{all}");
        assert!(
            all.contains("signature not relied on: the artifact shown does not match the digest")
        );
    }
}

#[test]
fn an_unsigned_or_unaccepted_artifact_says_so() {
    let cat = load_fixture("ai-catalog.json");
    let mut s = ViewState::new();
    s.show(artifact(b"{}", Integrity::Matches));
    let all = text(&draw(&cat, &s));
    assert!(all.contains("digest matches (source not authenticated)"));
    assert!(all.contains("not signed"));

    s.show(signed(
        b"{}",
        Integrity::Matches,
        Signature::NotRelied("signature rejected: bad\u{1b}[2J".into()),
    ));
    let lines = draw(&cat, &s);
    no_control_cell(&lines);
    let all = text(&lines);
    assert!(all.contains("digest matches (source not authenticated)"));
    assert!(all.contains("signature not relied on: signature rejected: bad\u{FFFD}[2J"));
    assert!(!all.contains("signed by"));
}
