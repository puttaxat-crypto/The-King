//! The Tool Sets' Buttons tab: a LISP program's `*CC-BUTTONS*` become buttons (its groups,
//! labels and icons), its other commands get buttons of their own, a click runs the command, and
//! BUTTONS shows the tab.

use cadcraft_engine::Session;
use cadcraft_ui_egui::{CadApp, Services};
use egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

const PROGRAM: &str = r#"
(defun c:HELLO () (setq hello-ran (1+ (if hello-ran hello-ran 0))) (princ))
(defun c:OTHER () (princ))
(setq *CC-BUTTONS*
  (list
    (list "ຕາຕະລາງ" "ຕາຕະລາງເຫຼັກ (BBS)" "HELLO" "ສ້າງຕາຕະລາງ" "Qk0+AAAAAAAAADYAAAAoAAAAAgAAAAEAAAABABgAAAAAAAgAAADEDgAAxA4AAAAAAAAAAAAAAAD//wAAAAA=")
    (list "ຕາຕະລາງ" "Not loaded yet" "NOSUCHCMD")
    (list "View" "Zoom all" "^C^C_ZOOM E")
    "not a button"
    (list "Only label")))
"#;

fn harness(app: CadApp) -> Harness<'static, CadApp> {
    let mut h = Harness::builder()
        .with_context_setup(cadcraft_ui_egui::framework::install_headless)
        .with_size(vec2(1400.0, 900.0))
        .with_step_dt(1.0 / 60.0)
        .build_ui_state(
            |ui, app: &mut CadApp| {
                app.logic(&ui.ctx().clone());
                app.ui(ui);
            },
            app,
        );
    h.run_steps(4);
    h
}

fn lisp(app: &mut CadApp, code: &str) -> String {
    app.run("lisp", json!({ "code": code })).unwrap()["value"].as_str().unwrap_or_default().to_string()
}

#[test]
fn loading_a_program_with_buttons_opens_the_tab_and_a_click_runs_the_command() {
    let mut app = CadApp::new(Session::default(), Services::default());
    app.ui.in_window_menu = false;
    let mut h = harness(app);
    assert_eq!(h.state().ui.toolset_tab, "Drafting");
    h.state_mut().run("appload", json!({ "name": "prog.lsp", "text": PROGRAM })).unwrap();
    h.run_steps(4);
    assert_eq!(h.state().ui.toolset_tab, "Buttons", "the tab opens by itself");
    // The engine's list (what the JSON command BUTTONS answers).
    let listed = h.state_mut().run("buttons", json!({})).unwrap();
    assert_eq!(listed["buttons"].as_array().unwrap().len(), 3, "{listed}");
    assert_eq!(listed["buttons"][0]["group"], "ຕາຕະລາງ");
    assert_eq!(listed["buttons"][0]["icon"], true);
    assert_eq!(listed["buttons"][0]["known"], true);
    assert_eq!(listed["buttons"][1]["known"], false);
    assert_eq!(listed["buttons"][2]["command"], "ZOOM E", "menu macro marks dropped");
    assert_eq!(listed["commands"], json!(["OTHER"]));
    // The group headers, the buttons and the other LISP command.
    h.get_by_label("ຕາຕະລາງ");
    h.get_by_label("LISP Commands");
    h.get_by_label("OTHER");
    h.get_by_label("Load Application...");
    h.get_by_label("ຕາຕະລາງເຫຼັກ (BBS)").click();
    h.run_steps(4);
    assert_eq!(lisp(h.state_mut(), "hello-ran"), "1", "a click runs the LISP command");
    h.get_by_label("ຕາຕະລາງເຫຼັກ (BBS)").click();
    h.run_steps(4);
    assert_eq!(lisp(h.state_mut(), "hello-ran"), "2");
    // A command that isn't there can't be pressed.
    h.get_by_label("Not loaded yet").click();
    h.run_steps(4);
    assert!(h.state().session.running.is_none());
    // A button with inputs: ZOOM E runs to its end.
    let mark = h.state().session.log_mark();
    h.get_by_label("Zoom all").click();
    h.run_steps(4);
    assert!(h.state().session.running.is_none(), "ZOOM E finished");
    let log = h.state().session.log_since(mark).to_vec();
    assert!(log.iter().any(|l| l.to_ascii_uppercase().contains("ZOOM")), "{log:?}");
    if let Ok(dir) = std::env::var("BUTTONS_SHOT") {
        h.render().unwrap().save(dir).unwrap();
    }
    // Back on Drafting, BUTTONS brings the tab back; a second load does not switch tabs again.
    h.state_mut().ui.toolset_tab = "Drafting".into();
    h.run_steps(2);
    assert_eq!(h.state().ui.toolset_tab, "Drafting", "the tab opens once, not every frame");
    assert!(h.state_mut().cmdline("BUTTONS").is_none());
    h.run_steps(2);
    assert_eq!(h.state().ui.toolset_tab, "Buttons");
}

#[test]
fn without_lisp_the_tab_offers_load_application() {
    let mut app = CadApp::new(Session::default(), Services::default());
    app.ui.in_window_menu = false;
    app.ui.toolset_tab = "Buttons".into();
    let mut h = harness(app);
    h.get_by_label("Load Application...");
    let listed = h.state_mut().run("buttons", json!({})).unwrap();
    assert_eq!(listed, json!({ "buttons": [], "commands": [] }));
}

/// The real ABUT_REBAR_3D_v28.lsp, loaded over test stand-ins for v25: every button of its list
/// is shown, and the BBS table button runs ABUTTAB, which draws the table.
#[test]
fn abut_v28_buttons() {
    let Ok(dir) = std::env::var("ABUT_V28_DIR") else { return };
    let mut app = CadApp::new(Session::default(), Services::default());
    app.ui.in_window_menu = false;
    let mut h = harness(app);
    for f in ["harness.lsp", "stubs12.lsp", "ABUT_REBAR_3D_v28.lsp"] {
        let r = h.state_mut().run("appload", json!({ "path": format!("{dir}/{f}") })).unwrap();
        assert!(r.get("error").is_none(), "{f}: {r}");
    }
    h.run_steps(6);
    assert_eq!(h.state().ui.toolset_tab, "Buttons");
    let listed = h.state_mut().run("buttons", json!({})).unwrap();
    let buttons = listed["buttons"].as_array().unwrap();
    assert_eq!(buttons.len(), 20, "{listed}");
    for b in buttons {
        assert_eq!(b["known"], true, "{b}");
        h.get_by_label(b["label"].as_str().unwrap());
    }
    println!("{}", serde_json::to_string_pretty(&listed).unwrap());
    let before = h.state().session.doc().unwrap().model.iter().count();
    h.get_by_label("ຕາຕະລາງເຫຼັກ (BBS)").click();
    for _ in 0..40 {
        h.run_steps(2);
        // The table asks for its corner: Enter takes the automatic place.
        if h.state().session.lisp_running() {
            h.state_mut().cmdline("");
        }
        if !h.state().session.lisp_running() && lisp(h.state_mut(), "ab:ran") == "\"ABUTTAB\"" {
            break;
        }
    }
    assert_eq!(lisp(h.state_mut(), "ab:ran"), "\"ABUTTAB\"");
    let after = h.state().session.doc().unwrap().model.iter().count();
    assert!(after > before, "ABUTTAB drew the table ({before} -> {after})");
    for label in ["ເບິ່ງຈາກເທິງ (Top)", "3D ມຸມ SW", "ເບິ່ງທັງໝົດ (Zoom E)"] {
        h.get_by_label(label).click();
        h.run_steps(3);
        assert!(h.state().session.running.is_none(), "{label}");
    }
    if let Ok(path) = std::env::var("BUTTONS_SHOT_V28") {
        h.run_steps(4);
        h.render().unwrap().save(path).unwrap();
    }
}
