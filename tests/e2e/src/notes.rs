//! The fixture hApp's bundle, both of its keys and its approvals.

use crate::{hctk_typing, root, CliOutput, McpClient, Setup};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const PASSPHRASE: &str = "only for the sandbox";

/// The files of one bundle, in a directory that goes with the sandbox.
pub struct Files {
    pub state: PathBuf,
    pub profile: PathBuf,
    pub credentials: PathBuf,
    pub bundle: PathBuf,
}

impl Files {
    /// Copies a manifest and its profile from `fixtures/manifests`.
    pub fn new(directory: &Path, name: &str) -> Self {
        let from = root().join("fixtures/manifests");
        std::fs::create_dir_all(directory.join("state")).unwrap();
        for extension in ["toml", "yaml"] {
            let file = format!("{name}.{extension}");
            std::fs::copy(from.join(&file), directory.join(&file)).unwrap();
        }
        Self {
            state: directory.join("state"),
            profile: directory.join(format!("{name}.toml")),
            credentials: directory.join("credentials/read.json"),
            bundle: directory.join("dist"),
        }
    }

    pub fn manifest(&self) -> PathBuf {
        self.profile.with_extension("yaml")
    }

    /// Runs `hctk` with this profile and its own state directory.
    pub fn hctk(&self, args: &[&str], typed: &str) -> CliOutput {
        let profile = ["--profile", self.profile.to_str().unwrap(), "--json"];
        let env = [("XDG_STATE_HOME", self.state.to_str().unwrap())];
        hctk_typing(&[&profile[..], args].concat(), &env, typed)
    }

    pub fn with_credentials(&self, args: &[&str], typed: &str) -> CliOutput {
        let credentials = ["--credentials", self.credentials.to_str().unwrap()];
        self.hctk(&[args, &credentials].concat(), typed)
    }

    /// Puts a DNA hash in the manifest, and builds the bundle.
    pub fn build(&self, dna_hash: &str) -> Value {
        let text = std::fs::read_to_string(self.manifest()).unwrap();
        std::fs::write(self.manifest(), text.replace("DNA_HASH", dna_hash)).unwrap();
        let (manifest, out) = (self.manifest(), self.bundle.clone());
        let args = [manifest.to_str().unwrap(), out.to_str().unwrap()];
        let checked = self.hctk(&["happ", "check", args[0]], "");
        assert_eq!(checked.exit_code, 0, "{}", checked.stdout);
        assert_eq!(checked.json()["result"]["not_granted"], json!([]));
        let built = self.hctk(&["happ", "build", args[0], args[1]], "");
        assert_eq!(built.exit_code, 0, "{}", built.stdout);
        built.json()["result"].clone()
    }

    pub fn server_args(&self) -> [&str; 7] {
        [
            "happ",
            "--bundle",
            self.bundle.to_str().unwrap(),
            "--profile",
            self.profile.to_str().unwrap(),
            "--credentials",
            self.credentials.to_str().unwrap(),
        ]
    }

    pub fn server(&self) -> McpClient {
        let env = [("XDG_STATE_HOME", self.state.to_str().unwrap())];
        McpClient::connect_to(&self.server_args(), &env)
    }

    pub fn call(&self, tool: &str, input: &Value) -> CliOutput {
        let bundle = self.bundle.to_str().unwrap();
        let input = input.to_string();
        self.with_credentials(&["happ", "call", bundle, tool, "--input-json", &input], "")
    }

    /// Runs a tool through both programs and returns their one answer. The two approvals
    /// of a write tool differ in what makes each unique, and in nothing else.
    pub fn both(&self, mcp: &mut McpClient, tool: &str, input: Value) -> Result<Value, Value> {
        let over_cli = self.call(tool.split_once('_').unwrap().1, &input);
        let over_mcp = mcp.call(tool, input);
        let alike = |value: &Value| {
            let mut value = value.clone();
            if let Some(id) = value["result"]["approval_id"].as_str().map(str::to_owned) {
                value["result"]["expires_at"] = Value::Null;
                value = serde_json::from_str(&value.to_string().replace(&id, "ID")).unwrap();
            }
            value
        };
        let value = match &over_mcp {
            Ok(value) | Err(value) => value,
        };
        assert_eq!(alike(&over_cli.json()), alike(value), "{tool}");
        assert_eq!(over_cli.exit_code == 0, over_mcp.is_ok(), "{tool}");
        over_mcp
    }

    pub fn record(&self, id: &str) -> PathBuf {
        let records = self.state.join("hctk/sandbox/approvals");
        records.join(format!("{id}.json"))
    }

    /// Says that an approval was used, even if its record does not.
    pub fn marker(&self, id: &str) -> PathBuf {
        self.record(id).with_extension("used")
    }

    pub fn state_of(&self, id: &str) -> Value {
        let shown = self.hctk(&["approval", "show", id], "");
        assert_eq!(shown.exit_code, 0, "{}", shown.stdout);
        shown.json()["result"]["state"].clone()
    }

    /// Prepares a write, and returns its approval's id.
    pub fn prepare(&self, body: &str) -> String {
        let asked = self.call("write_note", &json!({ "body": body }));
        assert_eq!(asked.exit_code, 0, "{}", asked.stdout);
        let id = &asked.json()["result"]["approval_id"];
        id.as_str().unwrap().to_owned()
    }

    /// Changes an approval on disk, as someone with an editor would.
    pub fn edit(&self, id: &str, change: impl Fn(&mut Value)) {
        let path = self.record(id);
        let mut record = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(&mut record);
        std::fs::write(&path, record.to_string()).unwrap();
    }

    pub fn approve(&self, id: &str, passphrase: &str) -> CliOutput {
        self.with_credentials(&["approve", id], &format!("{passphrase}\n"))
    }
}

/// The fixture hApp with both of its keys, and its bundle.
pub struct Notes {
    pub setup: Setup,
    pub files: Files,
}

impl Notes {
    pub async fn start() -> Self {
        let mut setup = Setup::start().await;
        let files = Files::new(&setup.sandbox.path().join("tool4"), "fixture");
        setup.profile = files.profile.clone();
        setup.credentials = files.credentials.clone();
        let created = setup.admin_command(["grant", "create"]);
        assert_eq!(created.exit_code, 0, "{}", created.stdout);
        files.build(setup.stored()["dna_hash"].as_str().unwrap());
        Self { setup, files }
    }

    pub fn grant_writes(&self) -> CliOutput {
        let port = self.setup.sandbox.admin_port().to_string();
        let bundle = self.files.bundle.to_str().unwrap();
        let args = ["grant", "create_write", &port, "--bundle", bundle];
        let created = self.files.hctk(&args, &format!("{PASSPHRASE}\n"));
        assert_eq!(created.exit_code, 0, "{}", created.stdout);
        created
    }

    pub async fn length(&self) -> usize {
        self.setup.chain().await.length
    }
}

pub fn refused(output: &CliOutput, exit_code: i32, code: &str) -> Value {
    assert_eq!(output.exit_code, exit_code, "{}", output.stdout);
    let error = output.json();
    assert_eq!(error["code"], code, "{error}");
    error
}
