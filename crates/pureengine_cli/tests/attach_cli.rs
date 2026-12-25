//! End-to-end live attach test over a local Unix Domain Socket (ADR-0012).

#[cfg(unix)]
mod unix_attach {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::{fs::PermissionsExt, net::UnixStream},
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    use serde_json::{Value, json};

    fn pure_bin() -> &'static str {
        env!("CARGO_BIN_EXE_pure")
    }

    #[test]
    fn sim_control_socket_auth_call_attach_and_mcp_attach_share_live_world() {
        let dir = std::env::temp_dir().join(format!(
            "pure-attach-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(
            dir.join("project.toml"),
            "[project]\nname = \"attach-demo\"\nentry = \"scripts/main.lua\"\ndimension = \"2d\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("scripts/main.lua"), "-- live attach test\n").unwrap();

        let sock = dir.join("sim.sock");
        let token_path = dir.join("sim.sock.token");

        let mut sim = Command::new(pure_bin())
            .args([
                "sim",
                dir.to_str().unwrap(),
                "--no-render",
                "--control-socket",
                sock.to_str().unwrap(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn pure sim");

        // Wait for socket and token files to appear.
        let deadline = Instant::now() + Duration::from_secs(10);
        while (!sock.exists() || !token_path.exists()) && Instant::now() < deadline {
            if let Ok(Some(status)) = sim.try_wait() {
                panic!("pure sim exited early with {status}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(sock.exists(), "control socket did not appear");
        assert!(token_path.exists(), "token file did not appear");

        // Verify 0600 permissions on both socket and token.
        let sock_mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        let tok_mode = std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(sock_mode, 0o600, "socket perms must be 0600");
        assert_eq!(tok_mode, 0o600, "token perms must be 0600");

        // Unauthorized token must be rejected.
        {
            let mut stream = UnixStream::connect(&sock).unwrap();
            writeln!(stream, "{}", json!({"auth": "wrong-token"})).unwrap();
            stream.flush().unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            let resp: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(resp["error"]["code"], -32001);
        }

        // `pure call --attach` spawns an entity in the live simulator world.
        let spawn_out = Command::new(pure_bin())
            .args([
                "--json",
                "call",
                "world.spawn",
                "--attach",
                sock.to_str().unwrap(),
                "--params",
                r#"{"name":"live-marker","components":{"Marker":{"v":42}}}"#,
            ])
            .output()
            .expect("pure call --attach");
        assert!(
            spawn_out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&spawn_out.stderr)
        );
        let spawned_json: Value = serde_json::from_slice(&spawn_out.stdout).unwrap();
        let entity_id = spawned_json["result"]["entity"]
            .as_str()
            .expect("entity id")
            .to_string();

        // `pure mcp --attach` attaches to the SAME live world and queries that entity.
        let mut mcp = Command::new(pure_bin())
            .args(["mcp", "--attach", sock.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn pure mcp --attach");
        {
            let stdin = mcp.stdin.as_mut().unwrap();
            writeln!(
                stdin,
                "{}",
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})
            )
            .unwrap();
            writeln!(
                stdin,
                "{}",
                json!({
                    "jsonrpc":"2.0",
                    "id":2,
                    "method":"tools/call",
                    "params":{"name":"query","arguments":{"with":["Marker"],"components":["Marker"]}}
                })
            )
            .unwrap();
            stdin.flush().unwrap();
        }
        drop(mcp.stdin.take());
        let mcp_out = mcp.wait_with_output().expect("mcp wait");
        assert!(
            mcp_out.status.success(),
            "mcp stderr: {}",
            String::from_utf8_lossy(&mcp_out.stderr)
        );
        let lines: Vec<Value> = String::from_utf8_lossy(&mcp_out.stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["result"]["session_mode"], "attached");
        let text = lines[1]["result"]["content"][0]["text"].as_str().unwrap();
        let query_val: Value = serde_json::from_str(text).unwrap();
        assert_eq!(query_val["matches"][0]["entity"], entity_id);
        assert_eq!(query_val["matches"][0]["components"]["Marker"]["v"], 42);

        // Cleanly quit simulator via --attach.
        let quit_out = Command::new(pure_bin())
            .args([
                "call",
                "app.quit",
                "--attach",
                sock.to_str().unwrap(),
                "--params",
                r#"{"code":0}"#,
            ])
            .output()
            .expect("quit");
        assert!(quit_out.status.success());
        let sim_status = sim.wait().expect("sim wait");
        assert!(sim_status.success(), "sim status: {sim_status}");

        // Socket and token are cleaned up on Drop.
        assert!(!sock.exists(), "socket should be removed on shutdown");
        assert!(!token_path.exists(), "token should be removed on shutdown");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
