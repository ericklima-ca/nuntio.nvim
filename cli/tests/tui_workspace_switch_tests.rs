//! Switching workspaces must never lose, leak, or silently move unsaved drafts, and every
//! workspace listed on the Workspaces screen must be reachable from the keyboard.

use std::fs;
use std::path::Path;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nuntio::app::AppContext;
use nuntio::app::drafts::{load_workspace_drafts, save_workspace_drafts};
use nuntio::app::execution::ExecutionService;
use nuntio::app::paths::AppPaths;
use nuntio::app::workspace::discover_workspace;
use nuntio::tui::action::{Effect, Overlay, Screen};
use nuntio::tui::app::{TuiApp, TuiLaunchOptions};
use nuntio::tui::render::render_app;
use nuntio::tui::switcher::WorkspaceTarget;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::TempDir;

const PERSONAL_ID: &str = "personal:personal";

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

/// Apply a key the way the runtime loop does, including session saves and background indexing.
fn press(app: &mut TuiApp, ev: KeyEvent) {
    let effects = app.handle_key(ev);
    run_effects(app, effects);
}

fn run_effects(app: &mut TuiApp, effects: Vec<Effect>) {
    for effect in effects {
        match effect {
            Effect::SaveSession => app.save_session_now(),
            Effect::StartAsyncWorkspaceLoad {
                load_id,
                project,
                discovery_cfg,
                transport,
                ..
            } => {
                let result = discover_workspace(
                    &project.id,
                    &project.target_path,
                    discovery_cfg.as_ref(),
                    transport,
                );
                let follow = app.apply_async_workspace_result(load_id, result);
                run_effects(app, follow);
            }
            Effect::StartExecution(_) => panic!("switching workspaces must never send a request"),
            _ => {}
        }
    }
}

fn type_str(app: &mut TuiApp, text: &str) {
    for ch in text.chars() {
        press(app, key(KeyCode::Char(ch)));
    }
}

fn launch(app_dir: &TempDir, options: TuiLaunchOptions) -> (TuiApp, AppPaths) {
    let paths = AppPaths::from_root(app_dir.path());
    let ctx = AppContext::load(paths.clone()).unwrap();
    let mut app = TuiApp::initialize(ctx, options, None, None).unwrap();
    app.async_workspace_indexing = true; // as in the real runtime
    (app, paths)
}

fn launch_personal(app_dir: &TempDir) -> (TuiApp, AppPaths) {
    launch(
        app_dir,
        TuiLaunchOptions {
            workspace_slug: Some("personal".to_string()),
            ..Default::default()
        },
    )
}

/// Compose an unsaved draft with `Ctrl+N`.
fn compose_draft(app: &mut TuiApp, url_without_scheme: &str) {
    press(app, ctrl('n'));
    type_str(app, url_without_scheme);
    press(app, key(KeyCode::Enter));
}

fn project_dir(request: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("api.http"),
        format!("### {request}\nGET https://example.com/{request}\n"),
    )
    .unwrap();
    dir
}

fn register(app: &mut TuiApp, alias: &str, path: &Path) -> String {
    app.registry
        .add(alias, path, Some(alias.to_string()), None)
        .unwrap();
    app.registry.get(alias).unwrap().id.clone()
}

fn active_id(app: &TuiApp) -> &str {
    &app.active_project.as_ref().expect("a workspace is open").id
}

fn drafts_on_disk(paths: &AppPaths, workspace_id: &str) -> String {
    load_workspace_drafts(paths, workspace_id).join("\n\n")
}

/// Opening a registered project indexes it in the background. Drafts of the workspace being left
/// must stay with it instead of being written over the drafts of the project being opened.
#[test]
fn opening_a_registered_project_keeps_each_workspaces_drafts_separate() {
    let app_dir = TempDir::new().unwrap();
    let shop = project_dir("cart");
    let (mut app, paths) = launch_personal(&app_dir);
    let shop_id = register(&mut app, "shop", shop.path());
    save_workspace_drafts(
        &paths,
        &shop_id,
        &["### Shop draft\nGET https://shop.example.com/own".to_string()],
    )
    .unwrap();

    compose_draft(&mut app, "personal.example.com/mine");
    let effects = app.start_async_open_registered_project("shop").unwrap();
    run_effects(&mut app, effects);

    assert_eq!(active_id(&app), shop_id);
    let shop_drafts = drafts_on_disk(&paths, &shop_id);
    assert!(
        shop_drafts.contains("shop.example.com/own"),
        "{shop_drafts}"
    );
    assert!(
        !shop_drafts.contains("personal.example.com"),
        "{shop_drafts}"
    );
    assert!(drafts_on_disk(&paths, PERSONAL_ID).contains("personal.example.com/mine"));
}

fn screen(app: &TuiApp) -> String {
    let (width, height) = (120, 40);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render_app(frame, app)).unwrap();
    let buf = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n")
        .collect()
}

fn open_folder(app: &mut TuiApp, path: &Path) {
    let effects = app.request_workspace_switch(WorkspaceTarget::Path(path.to_path_buf()));
    run_effects(app, effects);
}

/// Pick an entry of the draft modal by the start of its label, using only the keyboard.
fn choose(app: &mut TuiApp, label: &str) {
    for _ in 0..4 {
        if screen(app).contains(&format!("▸ {label}")) {
            press(app, key(KeyCode::Enter));
            return;
        }
        press(app, key(KeyCode::Down));
    }
    panic!("no choice starts with '{label}':\n{}", screen(app));
}

fn asks_about_drafts(app: &TuiApp) -> bool {
    matches!(app.overlay, Some(Overlay::ConfirmSwitchWorkspace { .. }))
}

fn selected_url(app: &TuiApp) -> String {
    app.effective_selected_block().expect("a request").url
}

#[test]
fn keeping_drafts_restores_them_exactly_on_return() {
    let app_dir = TempDir::new().unwrap();
    let folder = project_dir("cart");
    let (mut app, paths) = launch_personal(&app_dir);
    // Drafts on disk are redacted, so only the in-memory copy can bring this token back
    compose_draft(&mut app, "api.example.com/me?token=sk_literal_secret_42");
    let draft_id = app.selected_request_id.clone();

    open_folder(&mut app, folder.path());
    assert!(asks_about_drafts(&app));
    assert_eq!(active_id(&app), PERSONAL_ID, "nothing happens until asked");
    let modal = screen(&app);
    assert!(modal.contains("Personal has 1 unsaved draft."));
    assert!(modal.contains("left off."), "cut off:\n{modal}");

    choose(&mut app, "Keep it in Personal");
    assert_ne!(active_id(&app), PERSONAL_ID);
    assert!(app.scratchpad_snippets.is_empty());
    assert!(screen(&app).contains("1 draft kept in Personal"));
    assert!(!drafts_on_disk(&paths, PERSONAL_ID).contains("sk_literal_secret_42"));

    press(&mut app, key(KeyCode::Char('p')));
    press(&mut app, key(KeyCode::Char('P')));
    assert_eq!(active_id(&app), PERSONAL_ID);
    assert_eq!(app.selected_request_id, draft_id);
    assert!(
        app.tab_bar
            .tabs
            .iter()
            .any(|t| Some(&t.request_id) == draft_id.as_ref())
    );
    assert_eq!(
        selected_url(&app),
        "https://api.example.com/me?token=sk_literal_secret_42"
    );
}

#[test]
fn bringing_drafts_moves_them_and_adds_to_existing_ones() {
    let app_dir = TempDir::new().unwrap();
    let shop = project_dir("cart");
    let (mut app, paths) = launch_personal(&app_dir);
    let shop_id = register(&mut app, "shop", shop.path());
    save_workspace_drafts(
        &paths,
        &shop_id,
        &["### Shop draft\nGET https://shop.example.com/own".to_string()],
    )
    .unwrap();
    compose_draft(&mut app, "api.example.com/mine");

    // A registered folder is opened as its project, which is indexed in the background
    open_folder(&mut app, shop.path());
    choose(&mut app, "Bring it to shop");

    assert_eq!(active_id(&app), shop_id);
    assert_eq!(selected_url(&app), "https://api.example.com/mine");
    let shop_drafts = drafts_on_disk(&paths, &shop_id);
    assert!(
        shop_drafts.contains("shop.example.com/own"),
        "{shop_drafts}"
    );
    assert!(
        shop_drafts.contains("api.example.com/mine"),
        "{shop_drafts}"
    );
    assert_eq!(drafts_on_disk(&paths, PERSONAL_ID), "");
    assert_eq!(app.draft_count_for(PERSONAL_ID), 0);
}

/// Both drafts are called "Untitled Request" and have edits that only exist in memory.
#[test]
fn bringing_a_draft_with_a_taken_title_mixes_up_neither() {
    let app_dir = TempDir::new().unwrap();
    let folder = project_dir("cart");
    let (mut app, _) = launch_personal(&app_dir);
    compose_draft(
        &mut app,
        "api.example.com/personal?token=sk_literal_secret_1",
    );
    open_folder(&mut app, folder.path());
    choose(&mut app, "Keep it in Personal");
    compose_draft(&mut app, "api.example.com/folder?token=sk_literal_secret_2");

    let effects = app.request_workspace_switch(WorkspaceTarget::personal());
    run_effects(&mut app, effects);
    choose(&mut app, "Bring it to Personal");

    assert_eq!(
        selected_url(&app),
        "https://api.example.com/folder?token=sk_literal_secret_2"
    );
    assert_eq!(app.draft_count_for(PERSONAL_ID), 2);
    let original = app
        .workspace
        .as_ref()
        .unwrap()
        .all_requests()
        .into_iter()
        .find(|r| r.label == "Untitled Request")
        .map(|r| r.identity.stable_id.clone())
        .expect("the original draft");
    app.select_request_by_id(&original);
    assert_eq!(
        selected_url(&app),
        "https://api.example.com/personal?token=sk_literal_secret_1"
    );
}

#[test]
fn drafts_can_move_to_a_new_workspace_before_opening_the_target() {
    let app_dir = TempDir::new().unwrap();
    let folder = project_dir("cart");
    let (mut app, paths) = launch_personal(&app_dir);
    compose_draft(&mut app, "api.example.com/mine");

    open_folder(&mut app, folder.path());
    choose(&mut app, "Put it in a new workspace");
    // Esc goes back to the choices rather than dropping the switch
    press(&mut app, key(KeyCode::Esc));
    assert!(asks_about_drafts(&app));
    choose(&mut app, "Put it in a new workspace");

    // The workspace the drafts are already in is refused, and nothing moves
    type_str(&mut app, "Personal");
    press(&mut app, key(KeyCode::Enter));
    assert!(screen(&app).contains("already in that workspace"));
    assert_eq!(app.draft_count_for(PERSONAL_ID), 1);
    for _ in 0.."Personal".len() {
        press(&mut app, key(KeyCode::Backspace));
    }

    type_str(&mut app, "Side Project");
    press(&mut app, key(KeyCode::Enter));
    assert!(
        app.active_project
            .as_ref()
            .unwrap()
            .id
            .starts_with("unreg:")
    );
    assert_eq!(app.draft_count_for(PERSONAL_ID), 0);
    assert!(drafts_on_disk(&paths, "personal:side-project").contains("api.example.com/mine"));

    open_hub_entry(&mut app, "Side Project");
    assert_eq!(active_id(&app), "personal:side-project");
    assert_eq!(selected_url(&app), "https://api.example.com/mine");
}

#[test]
fn cancelling_keeps_the_workspace_and_its_draft() {
    let app_dir = TempDir::new().unwrap();
    let folder = project_dir("cart");
    let (mut app, _) = launch_personal(&app_dir);
    compose_draft(&mut app, "api.example.com/mine");

    for cancel in [
        |app: &mut TuiApp| press(app, key(KeyCode::Esc)),
        |app: &mut TuiApp| choose(app, "Cancel"),
    ] {
        open_folder(&mut app, folder.path());
        assert!(asks_about_drafts(&app));
        cancel(&mut app);
        assert!(app.overlay.is_none());
        assert_eq!(active_id(&app), PERSONAL_ID);
        assert_eq!(selected_url(&app), "https://api.example.com/mine");
    }
}

#[test]
fn the_modal_only_appears_when_there_is_something_to_lose() {
    let app_dir = TempDir::new().unwrap();
    let folder = project_dir("cart");
    let (mut app, _) = launch_personal(&app_dir);

    // A blank Ctrl+N tab is not worth asking about
    press(&mut app, ctrl('n'));
    press(&mut app, key(KeyCode::Esc));
    open_folder(&mut app, folder.path());
    assert!(!asks_about_drafts(&app));
    assert_ne!(active_id(&app), PERSONAL_ID);

    // Reopening the current workspace leaves nothing behind
    compose_draft(&mut app, "api.example.com/mine");
    open_folder(&mut app, folder.path());
    assert!(!asks_about_drafts(&app));
    assert_eq!(selected_url(&app), "https://api.example.com/mine");
}

#[test]
fn drafts_survive_switching_when_restore_drafts_is_off() {
    let app_dir = TempDir::new().unwrap();
    let folder = project_dir("cart");
    let paths = AppPaths::from_root(app_dir.path());
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(paths.config_file(), "[tui]\nrestore_drafts = false\n").unwrap();
    let (mut app, _) = launch_personal(&app_dir);
    compose_draft(&mut app, "api.example.com/mine");

    open_folder(&mut app, folder.path());
    assert!(screen(&app).contains("Kept until you quit"));
    choose(&mut app, "Keep it in Personal");
    assert_eq!(drafts_on_disk(&paths, PERSONAL_ID), "");

    open_hub_entry(&mut app, "Personal");
    assert_eq!(selected_url(&app), "https://api.example.com/mine");
}

#[test]
fn registering_a_folder_keeps_the_drafts_written_in_it() {
    let app_dir = TempDir::new().unwrap();
    let folder = project_dir("cart");
    let (mut app, _) = launch(
        &app_dir,
        TuiLaunchOptions {
            path: Some(folder.path().to_path_buf()),
            ..Default::default()
        },
    );
    compose_draft(&mut app, "api.example.com/mine");
    let old_id = active_id(&app).to_string();
    let new_id = register(&mut app, "shop", folder.path());
    assert_ne!(old_id, new_id);

    open_folder(&mut app, folder.path());
    if asks_about_drafts(&app) {
        choose(&mut app, "Keep it");
    }
    assert_eq!(active_id(&app), new_id);
    assert_eq!(selected_url(&app), "https://api.example.com/mine");
    assert_eq!(app.draft_count_for(&new_id), 1);
    assert_eq!(app.draft_count_for(&old_id), 0);
}

#[test]
fn a_failed_background_open_leaves_the_current_workspace_untouched() {
    let app_dir = TempDir::new().unwrap();
    let shop = project_dir("cart");
    let (mut app, _) = launch_personal(&app_dir);
    register(&mut app, "shop", shop.path());
    compose_draft(&mut app, "api.example.com/mine");

    let effects = app.start_async_open_registered_project("shop").unwrap();
    assert_eq!(active_id(&app), PERSONAL_ID, "still indexing");
    let Some(Effect::StartAsyncWorkspaceLoad { load_id, .. }) = effects.first() else {
        panic!("expected a background load");
    };
    let error = nuntio::error::NuntioError::InvalidArgument("disk unplugged".to_string());
    app.apply_async_workspace_result(*load_id, Err(error));

    assert_eq!(active_id(&app), PERSONAL_ID);
    assert_eq!(selected_url(&app), "https://api.example.com/mine");
}

#[test]
fn a_finished_background_open_cannot_replace_a_newer_choice() {
    let app_dir = TempDir::new().unwrap();
    let shop = project_dir("cart");
    let (mut app, _) = launch_personal(&app_dir);
    register(&mut app, "shop", shop.path());

    let effects = app.start_async_open_registered_project("shop").unwrap();
    press(&mut app, key(KeyCode::Char('p')));
    press(&mut app, key(KeyCode::Char('P')));
    run_effects(&mut app, effects);

    assert_eq!(active_id(&app), PERSONAL_ID);
    assert!(!app.workspace_loading);
}

/// Open an entry of the Workspaces screen by name with `p`, `j`/`k` and `Enter`.
fn open_hub_entry(app: &mut TuiApp, name: &str) {
    press(app, key(KeyCode::Char('p')));
    assert_eq!(app.screen, Screen::ProjectSelector);
    for _ in 0..20 {
        press(app, key(KeyCode::Char('k')));
    }
    for _ in 0..20 {
        if screen(app).contains(&format!("▸ {name}")) {
            press(app, key(KeyCode::Enter));
            return;
        }
        press(app, key(KeyCode::Char('j')));
    }
    panic!("'{name}' cannot be highlighted:\n{}", screen(app));
}

#[test]
fn every_kind_of_workspace_can_be_opened_from_the_list() {
    let app_dir = TempDir::new().unwrap();
    let shop = project_dir("cart");
    let folder = project_dir("loose");
    let folder_name = folder.path().file_name().unwrap().to_str().unwrap();
    let (mut app, _) = launch_personal(&app_dir);
    let shop_id = register(&mut app, "shop", shop.path());

    // Created from the command palette
    press(&mut app, key(KeyCode::Char(':')));
    type_str(&mut app, "create personal");
    press(&mut app, key(KeyCode::Enter));
    type_str(&mut app, "Commerce APIs");
    press(&mut app, key(KeyCode::Enter));
    assert_eq!(active_id(&app), "personal:commerce-apis");
    open_folder(&mut app, folder.path());

    open_hub_entry(&mut app, "Personal");
    assert_eq!(active_id(&app), PERSONAL_ID);
    open_hub_entry(&mut app, "Commerce APIs");
    assert_eq!(active_id(&app), "personal:commerce-apis");
    open_hub_entry(&mut app, "shop");
    assert_eq!(active_id(&app), shop_id);
    open_hub_entry(&mut app, folder_name);
    assert!(active_id(&app).starts_with("unreg:"));

    // Search covers local workspaces too
    press(&mut app, key(KeyCode::Char('p')));
    press(&mut app, key(KeyCode::Char('/')));
    type_str(&mut app, "commerce");
    press(&mut app, key(KeyCode::Enter));
    press(&mut app, key(KeyCode::Enter));
    assert_eq!(active_id(&app), "personal:commerce-apis");
}

/// Highlight an entry of the Workspaces screen by name.
fn highlight(app: &mut TuiApp, name: &str) {
    if app.screen != Screen::ProjectSelector {
        press(app, key(KeyCode::Char('p')));
    }
    for _ in 0..20 {
        press(app, key(KeyCode::Char('k')));
    }
    for _ in 0..20 {
        if screen(app).contains(&format!("▸ {name}")) {
            return;
        }
        press(app, key(KeyCode::Char('j')));
    }
    panic!("'{name}' cannot be highlighted:\n{}", screen(app));
}

fn create_workspace(app: &mut TuiApp, name: &str) {
    press(app, key(KeyCode::Char(':')));
    type_str(app, "create personal");
    press(app, key(KeyCode::Enter));
    type_str(app, name);
    press(app, key(KeyCode::Enter));
    if asks_about_drafts(app) {
        choose(app, "Keep it");
    }
}

fn confirm_delete(app: &mut TuiApp) {
    press(app, key(KeyCode::Char('d')));
    press(app, key(KeyCode::Tab));
    press(app, key(KeyCode::Enter));
}

fn trashed(paths: &AppPaths) -> Vec<std::path::PathBuf> {
    fs::read_dir(paths.trash_dir())
        .map(|dir| dir.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default()
}

#[test]
fn deleting_the_current_workspace_moves_files_and_drafts_to_the_trash() {
    let app_dir = TempDir::new().unwrap();
    let (mut app, paths) = launch_personal(&app_dir);
    create_workspace(&mut app, "Tesst");
    let id = "personal:tesst";
    let dir = paths.personal_workspace_dir("tesst");
    fs::write(
        dir.join("api.http"),
        "### a\nGET https://a.test\n\n### b\nGET https://b.test\n",
    )
    .unwrap();
    compose_draft(&mut app, "api.example.com/mine?token=sk_literal_secret_42");
    let cookies = nuntio::cookies::isolated_cookie_jar_path(&paths, id, &app.active_env);
    fs::create_dir_all(cookies.parent().unwrap()).unwrap();
    fs::write(&cookies, "secret cookie").unwrap();

    // Cancel is the default, and Esc works too
    highlight(&mut app, "Tesst");
    press(&mut app, key(KeyCode::Char('d')));
    assert!(screen(&app).contains("Moves 2 saved requests and 1 draft to the trash."));
    press(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none() && dir.is_dir());
    press(&mut app, key(KeyCode::Char('d')));
    press(&mut app, key(KeyCode::Tab));
    press(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none() && dir.is_dir());

    confirm_delete(&mut app);
    assert_eq!(app.screen, Screen::ProjectSelector);
    assert_eq!(active_id(&app), PERSONAL_ID);
    assert!(!dir.exists());
    let list = screen(&app);
    assert!(list.contains("Moved Tesst to the trash"), "{list}");
    assert!(!list.contains("Tesst  Local workspace"), "{list}");

    let trash = trashed(&paths);
    assert_eq!(trash.len(), 1);
    assert!(trash[0].join("api.http").is_file());
    let drafts = fs::read_to_string(trash[0].join("unsaved-drafts.http")).unwrap();
    assert!(drafts.contains("api.example.com/mine"), "{drafts}");
    assert!(!drafts.contains("sk_literal_secret_42"), "{drafts}");

    // A new workspace with the same name inherits nothing
    assert!(!cookies.exists());
    assert!(!app.session.projects.contains_key(id));
    create_workspace(&mut app, "Tesst");
    assert_eq!(active_id(&app), id);
    assert_eq!(app.draft_count_for(id), 0);
    assert_eq!(app.workspace.as_ref().unwrap().total_requests(), 0);
}

#[test]
fn deleting_another_workspace_leaves_the_current_one_alone() {
    let app_dir = TempDir::new().unwrap();
    let (mut app, paths) = launch_personal(&app_dir);
    create_workspace(&mut app, "Old");
    create_workspace(&mut app, "Keep");
    compose_draft(&mut app, "api.example.com/mine");

    highlight(&mut app, "Old");
    press(&mut app, key(KeyCode::Char('d')));
    assert!(screen(&app).contains("It has no saved requests or drafts."));
    press(&mut app, key(KeyCode::Esc));
    confirm_delete(&mut app);

    assert_eq!(trashed(&paths).len(), 1);
    assert_eq!(active_id(&app), "personal:keep");
    assert_eq!(selected_url(&app), "https://api.example.com/mine");
}

#[tokio::test]
async fn a_workspace_with_running_requests_cannot_be_deleted() {
    let app_dir = TempDir::new().unwrap();
    let (mut app, paths) = launch_personal(&app_dir);
    create_workspace(&mut app, "Busy");
    // Accepts the connection but never answers, so the request keeps running
    let silent_server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    compose_draft(
        &mut app,
        &format!("{}/slow", silent_server.local_addr().unwrap()),
    );
    let (events, _keep_open) = tokio::sync::mpsc::channel(8);
    for effect in app.handle_key(key(KeyCode::Char('r'))) {
        if let Effect::StartExecution(prepared) = effect {
            let (live, cancel) = ExecutionService::new(None)
                .unwrap()
                .spawn(*prepared, events.clone());
            app.register_started_execution(live, cancel);
        }
    }
    assert_eq!(app.active_execution_count(), 1);

    // Still true after moving to another workspace
    for _ in 0..2 {
        highlight(&mut app, "Busy");
        press(&mut app, key(KeyCode::Char('d')));
        assert!(app.overlay.is_none());
        assert!(screen(&app).contains("Cancel the running requests in Busy first"));
        press(&mut app, key(KeyCode::Char('P')));
        if asks_about_drafts(&app) {
            choose(&mut app, "Keep it");
        }
    }
    assert!(paths.personal_workspace_dir("busy").is_dir());
}

#[test]
fn deleting_says_when_drafts_cannot_be_recovered() {
    let app_dir = TempDir::new().unwrap();
    let paths = AppPaths::from_root(app_dir.path());
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(paths.config_file(), "[tui]\nrestore_drafts = false\n").unwrap();
    let (mut app, _) = launch_personal(&app_dir);
    create_workspace(&mut app, "Tesst");
    compose_draft(&mut app, "api.example.com/mine");

    highlight(&mut app, "Tesst");
    press(&mut app, key(KeyCode::Char('d')));
    assert!(screen(&app).contains("1 draft will be lost (restore_drafts is off)."));
    press(&mut app, key(KeyCode::Esc));
    confirm_delete(&mut app);
    assert!(!trashed(&paths)[0].join("unsaved-drafts.http").exists());
}

#[test]
fn removing_never_deletes_files_nuntio_does_not_own() {
    let app_dir = TempDir::new().unwrap();
    let folder = project_dir("loose");
    let shop = project_dir("cart");
    let name = folder.path().file_name().unwrap().to_str().unwrap();
    let (mut app, paths) = launch_personal(&app_dir);
    register(&mut app, "shop", shop.path());
    open_folder(&mut app, folder.path());

    // The open folder cannot be taken off the list, but it can once another one is open
    highlight(&mut app, name);
    press(&mut app, key(KeyCode::Char('d')));
    assert!(app.overlay.is_none());
    assert_eq!(app.opened_paths.len(), 1);
    press(&mut app, key(KeyCode::Char('P')));
    highlight(&mut app, name);
    press(&mut app, key(KeyCode::Char('d')));
    assert!(app.opened_paths.is_empty());

    highlight(&mut app, "shop");
    press(&mut app, key(KeyCode::Char('d')));
    assert!(matches!(
        app.overlay,
        Some(Overlay::ConfirmRemoveProject { .. })
    ));
    press(&mut app, key(KeyCode::Esc));

    // Personal is always there
    highlight(&mut app, "Personal");
    press(&mut app, key(KeyCode::Char('d')));
    assert!(app.overlay.is_none());
    assert!(screen(&app).contains("cannot be deleted"));

    assert!(folder.path().join("api.http").is_file());
    assert!(shop.path().join("api.http").is_file());
    assert!(paths.personal_workspace_dir("personal").is_dir());
    assert!(trashed(&paths).is_empty());
}

#[test]
fn renaming_a_workspace_keeps_its_drafts_and_folder() {
    let app_dir = TempDir::new().unwrap();
    let (mut app, paths) = launch_personal(&app_dir);
    create_workspace(&mut app, "tesst");
    compose_draft(&mut app, "api.example.com/mine");

    highlight(&mut app, "tesst");
    press(&mut app, key(KeyCode::Char('r')));
    assert!(screen(&app).contains("Name: tesst_"));
    assert!(screen(&app).contains("`--workspace tesst` stay the same"));

    // A taken name is refused and can be corrected
    press(&mut app, ctrl('u'));
    type_str(&mut app, "personal");
    press(&mut app, key(KeyCode::Enter));
    assert!(screen(&app).contains("already called"), "{}", screen(&app));
    press(&mut app, ctrl('u'));
    type_str(&mut app, "Quick tests");
    press(&mut app, key(KeyCode::Enter));

    assert!(app.overlay.is_none());
    assert!(screen(&app).contains("▸ Quick tests"), "still highlighted");
    assert_eq!(app.active_project.as_ref().unwrap().name, "Quick tests");
    assert_eq!(active_id(&app), "personal:tesst");
    assert_eq!(selected_url(&app), "https://api.example.com/mine");
    assert!(paths.personal_workspace_dir("tesst").is_dir());

    // The name survives a restart, and so does the draft
    app.save_session_now();
    let (mut app, _) = launch_personal(&app_dir);
    open_hub_entry(&mut app, "Quick tests");
    assert_eq!(active_id(&app), "personal:tesst");
    assert_eq!(app.active_project.as_ref().unwrap().name, "Quick tests");
    assert_eq!(app.draft_count_for("personal:tesst"), 1);

    // The old name is free again and does not lead back to the renamed workspace
    create_workspace(&mut app, "tesst");
    assert_eq!(active_id(&app), "personal:tesst-2");
    assert_eq!(app.draft_count_for("personal:tesst-2"), 0);
}

#[test]
fn renaming_a_registered_project_keeps_its_alias_and_files() {
    let app_dir = TempDir::new().unwrap();
    let shop = project_dir("cart");
    let (mut app, _) = launch_personal(&app_dir);
    register(&mut app, "shop", shop.path());

    highlight(&mut app, "shop");
    press(&mut app, key(KeyCode::Char('r')));
    press(&mut app, ctrl('u'));
    type_str(&mut app, "Web shop");
    press(&mut app, key(KeyCode::Enter));

    assert!(screen(&app).contains("▸ Web shop  (shop)"));
    let (app, _) = launch_personal(&app_dir);
    assert_eq!(app.registry.get("shop").unwrap().name, "Web shop");
    assert_eq!(fs::read_dir(shop.path()).unwrap().count(), 1);
}

#[test]
fn a_long_workspace_list_scrolls_to_the_highlight() {
    let app_dir = TempDir::new().unwrap();
    let (mut app, _) = launch_personal(&app_dir);
    for n in 0..30 {
        app.open_personal_workspace(&format!("space-{n:02}"))
            .unwrap();
    }
    press(&mut app, key(KeyCode::Char('p')));
    for _ in 0..40 {
        press(&mut app, key(KeyCode::Char('j')));
    }
    assert!(screen(&app).contains("▸ Space 29"), "{}", screen(&app));
}

#[test]
fn the_tree_nests_requests_under_files_under_folders() {
    let app_dir = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    fs::create_dir(root.path().join("examples")).unwrap();
    for (file, name) in [("demo.http", "ping"), ("grpc.http", "hello")] {
        fs::write(
            root.path().join("examples").join(file),
            format!("### {name}\nGET https://example.com/{name}\n"),
        )
        .unwrap();
    }
    let (app, _) = launch(
        &app_dir,
        TuiLaunchOptions {
            path: Some(root.path().to_path_buf()),
            ..Default::default()
        },
    );
    let tree = screen(&app);
    let column_of = |needle: &str| {
        let line = tree
            .lines()
            .find(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("'{needle}' is missing:\n{tree}"));
        line[..line.find(needle).unwrap()].chars().count()
    };
    assert!(tree.contains("2 files"));
    assert!(column_of("▾ examples/") < column_of("▾ demo"));
    assert!(column_of("▾ demo") < column_of("GET  ping"));
    assert_eq!(column_of("▾ demo"), column_of("▾ grpc"));
    assert!(tree.contains("│ │ GET  ping"), "{tree}");
}

/// Edits are stored per environment, but a draft has no saved source to fall back to: it must
/// look the same, and be kept or moved, whichever environment is active.
#[test]
fn changing_environment_does_not_hide_a_draft() {
    let app_dir = TempDir::new().unwrap();
    let folder = project_dir("cart");
    let (mut app, paths) = launch_personal(&app_dir);
    compose_draft(&mut app, "api.example.com/mine");
    let first_env = app.active_env.clone();

    press(&mut app, key(KeyCode::Char('E')));
    press(&mut app, key(KeyCode::Up));
    press(&mut app, key(KeyCode::Enter));
    assert_ne!(app.active_env, first_env);
    assert_eq!(selected_url(&app), "https://api.example.com/mine");
    app.save_session_now();
    assert!(drafts_on_disk(&paths, PERSONAL_ID).contains("api.example.com/mine"));

    open_folder(&mut app, folder.path());
    choose(&mut app, "Bring it to");
    assert_eq!(selected_url(&app), "https://api.example.com/mine");
}

#[test]
fn quitting_takes_two_presses_in_a_row() {
    let app_dir = TempDir::new().unwrap();
    let (mut app, _) = launch_personal(&app_dir);

    press(&mut app, key(KeyCode::Char('q')));
    assert!(!app.should_quit);
    assert!(screen(&app).contains("Press q again to quit"));

    // Any other key cancels, so the next `q` only asks again
    press(&mut app, key(KeyCode::Char('j')));
    assert!(!screen(&app).contains("again to quit"));
    press(&mut app, key(KeyCode::Char('q')));
    assert!(!app.should_quit);

    // So does waiting too long
    assert!(!app.expire_quit_prompt());
    app.quit_prompt.as_mut().unwrap().expires_at = Instant::now();
    assert!(app.expire_quit_prompt());
    assert!(!screen(&app).contains("again to quit"));
    press(&mut app, key(KeyCode::Char('q')));
    app.quit_prompt.as_mut().unwrap().expires_at = Instant::now();
    press(&mut app, key(KeyCode::Char('q')));
    assert!(!app.should_quit, "the first press had expired");

    press(&mut app, key(KeyCode::Char('q')));
    assert!(app.should_quit);
}

#[test]
fn quit_key_still_closes_other_screens_with_one_press() {
    let app_dir = TempDir::new().unwrap();
    let (mut app, _) = launch_personal(&app_dir);
    press(&mut app, key(KeyCode::Char('H')));
    assert_eq!(app.screen, Screen::History);
    press(&mut app, key(KeyCode::Char('q')));
    assert_eq!(app.screen, Screen::Workspace);
    assert!(app.quit_prompt.is_none());
}

#[test]
fn quitting_from_the_palette_is_immediate() {
    let app_dir = TempDir::new().unwrap();
    let (mut app, _) = launch_personal(&app_dir);
    press(&mut app, key(KeyCode::Char(':')));
    type_str(&mut app, "quit nuntio");
    press(&mut app, key(KeyCode::Enter));
    assert!(app.should_quit);
}

#[test]
fn quit_prompt_warns_about_edits_that_would_be_lost() {
    let app_dir = TempDir::new().unwrap();
    let folder = project_dir("cart");
    let (mut app, _) = launch_personal(&app_dir);
    let prompt = |app: &mut TuiApp| {
        app.quit_prompt = None;
        press(app, key(KeyCode::Char('q')));
        app.quit_prompt.clone().expect("a prompt").text
    };

    // Drafts are restored on the next launch, so there is nothing to warn about
    compose_draft(&mut app, "api.example.com/mine");
    assert_eq!(prompt(&mut app), "Press q again to quit");

    // Edits to a saved request are lost, even after moving to another workspace
    open_folder(&mut app, folder.path());
    choose(&mut app, "Keep it in Personal");
    press(&mut app, ctrl('l'));
    type_str(&mut app, "/edited");
    press(&mut app, key(KeyCode::Enter));
    let warning = "Unsaved edits in 1 request will be lost. Press q again to quit";
    assert_eq!(prompt(&mut app), warning);
    assert!(screen(&app).contains(warning));
    open_hub_entry(&mut app, "Personal");
    assert_eq!(prompt(&mut app), warning);

    // Saving clears the warning
    open_folder(&mut app, folder.path());
    choose(&mut app, "Keep it in Personal");
    press(&mut app, ctrl('s'));
    assert_eq!(prompt(&mut app), "Press q again to quit");
}

#[test]
fn quit_prompt_counts_drafts_when_they_are_not_restored() {
    let app_dir = TempDir::new().unwrap();
    let folder = project_dir("cart");
    let paths = AppPaths::from_root(app_dir.path());
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(paths.config_file(), "[tui]\nrestore_drafts = false\n").unwrap();
    let (mut app, _) = launch_personal(&app_dir);
    compose_draft(&mut app, "api.example.com/mine");
    open_folder(&mut app, folder.path());
    choose(&mut app, "Keep it in Personal");
    compose_draft(&mut app, "api.example.com/other");

    press(&mut app, key(KeyCode::Char('q')));
    assert!(screen(&app).contains("Unsaved edits in 2 requests will be lost."));
}
