//! Split tests use a disposable catalog and database, with a private IPC driver.
use std::{collections::HashMap, io::{BufRead, BufReader}, process::{Child, Command, Stdio}};
use crate::{common::workspace_root, service_bin};

pub struct Fixture {
    child: Child,
    pub env: HashMap<String, String>,
}

impl Fixture {
    pub fn start() -> Self {
        let binary = service_bin::path("lightning-data");
        let mut paths = vec![binary.parent().unwrap().to_owned()];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        let mut child = Command::new("python3")
            .arg("-B").arg(workspace_root().join("scripts/catalog_fixture.py"))
            .env("PATH", std::env::join_paths(paths).unwrap())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let mut fixture = Self { child, env: HashMap::new() };
        fixture.env = serde_json::from_str(&line).expect("catalog fixture startup");
        fixture
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let status = self.child.wait().unwrap();
        if !std::thread::panicking() {
            assert!(status.success(), "catalog fixture cleanup failed");
        }
    }
}

impl Fixture {
    pub fn spawn(&self, name: &'static str, extra: &[(&str, String)]) -> crate::common::ProcGuard {
        let mut cmd = Command::new(service_bin::path(name));
        for key in ["DATABASE_URL_FILE", "GATEWAY_AUTH_DATABASE_URL", "PERSIST_CONFIG",
                    "FUNDING_CONFIG", "RISK_FEED_GRPC_URL", "LIQUIDATOR_DB_URL",
                    "LIQUIDATOR_COMMAND_CHANNEL", "GATEWAY_OMS_MGMT_TARGETS",
                    "MATCHER_EXECUTION_DIR", "EXCHANGE_ARCHIVE_CONTROL"] {
            cmd.env_remove(key);
        }
        cmd.envs(&self.env)
            .env("AERON_TRANSPORT", "ipc")
            .env("PG_RECONCILE_SECS", "0")
            .env("PG_WRITER_QUEUE", "16384")
            .env("PERSIST_QUEUE_CAP", "16384")
            .env("REDIS_URL", "redis://127.0.0.1:1/0")
            .env("RUST_LOG", "warn");
        for (key, value) in extra {
            cmd.env(key, value);
        }
        crate::common::ProcGuard::spawn(name, &mut cmd).expect(name)
    }
}
