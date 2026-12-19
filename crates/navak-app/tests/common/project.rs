/// An ordinary visible project outside the hidden OS temp folder and the source
/// checkout, so repository discovery cannot attach the test to Navak's own Git tree.
pub(super) fn visible_project() -> tempfile::TempDir {
    let local = std::env::var_os("LOCALAPPDATA").expect("Windows local application data");
    tempfile::Builder::new()
        .prefix("navak-window-project-")
        .tempdir_in(local)
        .unwrap()
}
