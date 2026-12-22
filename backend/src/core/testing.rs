// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! What tests of the core and of every module start from: a folder in the place of `/`, a clock moved by hand, an
//! [`Env`] over both, and modules that record what the core does with them.

#![allow(dead_code, reason = "each module's tests use a part of it")]

pub mod random;
pub mod trial;

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dk::{Error, Map, Value, json};

use super::programs::ended;
use super::work::{Kind, Op, Stop};
use super::{Account, Clock, Core, Env, Fut, Module, Name, Programs, Root, Store};
use crate::diag::Diag;

/// A folder of its own for each test, removed afterwards.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("ayaneo3-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join("plugins/Ayaneo3Companion")).unwrap();
        Self(path)
    }

    /// With this DMI.
    pub fn of(vendor: &str, product: &str) -> Self {
        let root = Self::new();
        root.write("sys/class/dmi/id/sys_vendor", format!("{vendor}\n"));
        root.write("sys/class/dmi/id/product_name", format!("{product}\n"));
        root
    }

    /// With the DMI of the AYANEO 3.
    pub fn ayaneo3() -> Self {
        Self::of("AYANEO", "AYANEO 3")
    }

    pub fn root(&self) -> Root {
        Root::at(&self.0)
    }

    /// Write a file and the folders above it.
    pub fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    pub fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.0.join(path)).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Whether a program that has `path` in its command line still runs.
#[cfg(target_os = "linux")]
pub fn in_use(path: &std::path::Path) -> bool {
    let path = path.to_str().unwrap();
    std::fs::read_dir("/proc").unwrap().flatten().any(|entry| {
        let line = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        String::from_utf8_lossy(&line).contains(path)
    })
}

/// This test program with only the ignored test `name`: for what reads the environment or ends the process.
#[cfg(unix)]
pub fn alone(name: &str) -> std::process::Command {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", name, "--ignored", "--nocapture"]);
    command
}

/// Who owns the test's home folder: never root, as on a console.
#[cfg(unix)]
fn home_owner(home: &std::path::Path) -> (u32, u32) {
    let me = nix::unistd::geteuid();
    if me.is_root() {
        std::os::unix::fs::chown(home, Some(1000), Some(1000)).unwrap();
        return (1000, 1000);
    }
    (me.as_raw(), nix::unistd::getegid().as_raw())
}

#[cfg(not(unix))]
fn home_owner(_home: &std::path::Path) -> (u32, u32) {
    (1000, 1000)
}

/// An [`Env`] over `root` with a fake clock and programs that all succeed and say nothing; [`Diag::records`] has what
/// was logged.
pub fn env(root: &Scratch) -> Env {
    with_clock(root, Clock::fake())
}

/// An [`Env`] over `root` with this clock: a fake one that starts at another moment.
pub fn with_clock(root: &Scratch, clock: Clock) -> Env {
    let home = root.0.join("home/deck");
    std::fs::create_dir_all(&home).unwrap();
    let (uid, gid) = home_owner(&home);
    let diag = Diag::new(&root.root(), &clock);
    let settings = root.0.join("settings");
    Env {
        root: root.root(),
        clock,
        programs: Programs::fake(|_| ended(0, "")),
        saved: Store::new(&diag, &settings, "settings"),
        diag,
        settings,
        plugin: root.0.join("plugins/Ayaneo3Companion"),
        version: "2.0.0".into(),
        account: Some(Account {
            name: "deck".into(),
            home,
            uid,
            gid,
        }),
        emit: Arc::new(|_, _| {}),
        power_preset: Arc::default(),
        shared: Arc::default(),
    }
}

/// An [`Op`] of `module` as the core would pass it, and the signal that stops it.
pub fn op(env: &Env, module: Name, kind: Kind) -> (Op, Stop) {
    let stop = Stop::default();
    (Op::new(env, module, kind, &stop), stop)
}

/// Run an async test as the plugin runs: one thread, local tasks. Time is paused: it jumps to the next timer when
/// nothing else is left to do, so a wait of a minute takes none.
pub fn run<T>(test: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, test)
}

/// The cases of testdata/vectors.json, the answers of 1.5.0 (tests/vectors.py).
pub fn vectors(group: &str, what: &str) -> Vec<Value> {
    vectors_of(group, what).as_array().expect(what).clone()
}

/// An entry that is no list.
pub fn vectors_of(group: &str, what: &str) -> Value {
    let all: Value = serde_json::from_str(include_str!("../testdata/vectors.json")).unwrap();
    all[group][what].clone()
}

/// What a fake module does when a method ("start", "unload"... or a call's name) is called.
pub type Script = Rc<dyn Fn(Op, Vec<Value>) -> Fut<'static, Value>>;

/// A module that writes down what the core does: "tdp.start", "fan.fan_set_enabled [true]".
pub struct Fake {
    name: Name,
    log: Rc<RefCell<Vec<String>>>,
    scripts: RefCell<HashMap<&'static str, Script>>,
}

impl Fake {
    /// What to do instead of nothing.
    pub fn on<F: Future<Output = Result<Value, Error>> + 'static>(
        &self,
        method: &'static str,
        script: impl Fn(Op, Vec<Value>) -> F + 'static,
    ) {
        let script: Script = Rc::new(move |op, args| Box::pin(script(op, args)));
        self.scripts.borrow_mut().insert(method, script);
    }

    /// Fail with this text (a refusal).
    pub fn fails(&self, method: &'static str, text: &'static str) {
        self.on(method, move |_, _| async move { Err(Error::refusal(text)) });
    }

    async fn run(&self, what: &str, op: Op, args: Vec<Value>) -> Result<Value, Error> {
        let script = self.scripts.borrow().get(what).cloned();
        let mut line = format!("{}.{what}", self.name.as_str());
        if !args.is_empty() {
            line += &format!(" {}", Value::from(args.clone()));
        }
        self.log.borrow_mut().push(line);
        match script {
            Some(script) => script(op, args).await,
            None => Ok(Value::Null),
        }
    }
}

impl Module for Fake {
    fn start(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async { self.run("start", op, vec![]).await.map(drop) })
    }
    fn call(&self, op: Op, rpc: &'static str, args: Vec<Value>) -> Fut<'_, Value> {
        Box::pin(self.run(rpc, op, args))
    }
    fn state(&self) -> Map<String, Value> {
        Map::from_iter([(format!("{}_field", self.name.as_str()), json!(1))])
    }
    fn look(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async { self.run("look", op, vec![]).await.map(drop) })
    }
    fn reset_settings(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async { self.run("reset", op, vec![]).await.map(drop) })
    }
    fn closing(&self) {
        let line = format!("{}.closing", self.name.as_str());
        self.log.borrow_mut().push(line);
    }
    fn unload(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async { self.run("unload", op, vec![]).await.map(drop) })
    }
    fn uninstall(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async { self.run("uninstall", op, vec![]).await.map(drop) })
    }
}

/// The plugin with a [`Fake`] for every module on an AYANEO 3.
pub struct Fakes {
    pub root: Scratch,
    pub core: Rc<Core>,
    log: Rc<RefCell<Vec<String>>>,
    modules: Vec<Rc<Fake>>,
}

impl Fakes {
    pub fn new() -> Self {
        Self::over(Scratch::ayaneo3())
    }

    pub fn over(root: Scratch) -> Self {
        let log: Rc<RefCell<Vec<String>>> = Rc::default();
        let modules = Name::ALL.map(|name| {
            Rc::new(Fake {
                name,
                log: log.clone(),
                scripts: RefCell::default(),
            })
        });
        let dynamic = modules.iter().map(|m| m.clone() as Rc<dyn Module>);
        Self {
            core: Core::new(env(&root), dynamic.collect()),
            root,
            log,
            modules: modules.to_vec(),
        }
    }

    pub fn module(&self, name: Name) -> &Fake {
        &self.modules[name as usize]
    }

    /// What the core did since the last call, in order.
    pub fn did(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.borrow_mut())
    }
}
