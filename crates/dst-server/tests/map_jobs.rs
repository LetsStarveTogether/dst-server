use std::{fs, io, process::Command};

#[test]
fn broken_stdout_stops_before_the_next_room_is_saved() -> anyhow::Result<()> {
    let room = tempfile::tempdir()?;
    let root = room.path();
    fs::write(root.join("cluster.ini"), "")?;
    fs::create_dir(root.join("Master"))?;
    fs::write(root.join("Master/server.ini"), "")?;
    fs::write(root.join("seeds.jsonl"), "invalid\n{\"Master\":12346}\n")?;

    let (reader, writer) = io::pipe()?;
    drop(reader);
    let output = Command::new(env!("CARGO_BIN_EXE_dst-server"))
        .current_dir(root)
        .args(["map", "generate-many", "--source", ".", "seeds.jsonl"])
        .args(["--engine", "rust", "--maps", "maps"])
        .stdout(writer)
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("Broken pipe"), "{stderr}");
    assert!(!root.join("maps").exists());
    Ok(())
}
