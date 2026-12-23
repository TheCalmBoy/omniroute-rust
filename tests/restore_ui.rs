// Regression: picking a restore file must not clear the native file input
// (picker then reads "no file selected" while the summary names the file)
// nor hide the sqlite options (key field + Preview), stranding the flow.
const APP_JS: &str = include_str!("../src/server/dashboard_assets/app.js");

#[test]
fn picking_restore_file_keeps_input_and_sqlite_options() {
    // Pick logic lives in onRestoreFile; the change listener only
    // forwards to it with a visible-error catch.
    assert!(APP_JS.contains("$('st2-file').addEventListener('change'"));
    assert!(APP_JS.contains("onRestoreFile().catch"));
    let handler = APP_JS
        .split("const onRestoreFile = async () => {")
        .nth(1)
        .expect("restore file pick handler exists");
    let handler = &handler[..handler.find("const doRestore").expect("handler ends")];
    assert!(
        handler.contains("clearRestore(true)"),
        "file pick must keep the picked file in the input"
    );
    assert!(
        !handler.contains("clearRestore()") && !handler.contains("clearRestore(false)"),
        "file pick must not reset the input or hide sqlite options"
    );
    assert!(
        handler.contains("$('st2-sqlite-options').hidden = !isSqlite"),
        "sqlite options visibility follows detected format"
    );
}

#[test]
fn cancel_clears_restore_secrets_and_preview() {
    assert!(APP_JS.contains("sqlKey.value = '';"));
    assert!(APP_JS.contains("sqlEnv.value = '';"));
}
