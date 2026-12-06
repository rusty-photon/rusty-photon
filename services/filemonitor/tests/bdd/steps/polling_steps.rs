use crate::world::FilemonitorWorld;
use cucumber::when;
use tokio::time::{sleep, Duration};

#[when(expr = "the file content changes to {string}")]
fn file_content_changes(world: &mut FilemonitorWorld, content: String) {
    let path = world
        .temp_file_path
        .as_ref()
        .expect("temp file not created");
    std::fs::write(path, content).expect("failed to write to temp file");
}

#[when("I wait for the polling interval to elapse")]
async fn wait_for_polling(_world: &mut FilemonitorWorld) {
    sleep(Duration::from_millis(1500)).await;
}

#[cfg(unix)]
#[when("the monitored file becomes a pipe that the next poll's read waits on")]
async fn file_becomes_a_waiting_pipe(world: &mut FilemonitorWorld) {
    let path = world.temp_file_path.clone().expect("temp file not created");
    // The pipe takes the file's place in one rename, so every poll finds
    // one or the other: a poll before the rename reads the file.
    let pipe = path.with_extension("pipe");
    crate::world::make_pipe(&pipe).await;
    std::fs::rename(&pipe, &path).expect("failed to put the pipe in the file's place");
    world.hold_pipe_once_read().await;
}

#[when(expr = "the pipe delivers {string}")]
fn pipe_delivers(world: &mut FilemonitorWorld, content: String) {
    assert!(world.held_pipe.is_some(), "no read waits on the pipe");
    world.release_pipe(&content);
}
