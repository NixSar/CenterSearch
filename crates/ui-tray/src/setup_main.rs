//! `centersearch-setup`: installs, updates and removes CenterSearch on
//! Linux, for the account that starts it. Opened with a double click it shows
//! a window; in a terminal it asks there, or takes its answers as options:
//!
//! ```text
//! centersearch-setup --administrator-rights | --user-rights [--delete-index]
//! centersearch-setup --remove [--all | --keep]
//! ```
//!
//! Windows has an installer of its own.

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    linux::main()
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::{self, IsTerminal, Write};
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;

    use eframe::egui;
    use ui_tray::say;
    use ui_tray::setup::{
        ADMINISTRATOR_RIGHTS, AS_ROOT, Found, QUESTION, Setup, USER_RIGHTS, WARNING, missing,
    };

    const USAGE: &str = "\
usage: centersearch-setup
       centersearch-setup --administrator-rights | --user-rights [--delete-index]
       centersearch-setup --remove [--all | --keep]";
    /// The same, with the window, whether or not a terminal is there.
    const WINDOW: &str = "--window";
    const INSTALLED: &str = "CenterSearch is installed. It is in the applications menu.";
    const REMOVED: &str = "CenterSearch is removed.";
    const OLDER_GOES: &str = "This also deletes its index and settings. Your own files are not \
                              touched. Continue?";

    /// What is to be done.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Work {
        Install { administrator_rights: bool },
        Remove { all: bool },
    }

    fn work(setup: &Setup, work: Work, say: &dyn Fn(&str)) -> Result<(), String> {
        match work {
            Work::Install {
                administrator_rights,
            } => setup.install(administrator_rights, say),
            Work::Remove { all } => setup.remove(all, say),
        }
    }

    pub fn main() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let done = match channel::current_user() {
            Ok(user) if user == "0" => Err(AS_ROOT.to_owned()),
            Err(e) => Err(e.to_string()),
            Ok(_) => match args[..] {
                [] if io::stdin().is_terminal() => Setup::here().and_then(|s| ask(&s)),
                [] | [WINDOW] => window(false),
                ["--remove", WINDOW] => window(true),
                _ => Setup::here().and_then(|s| by_options(&s, &args)),
            },
        };
        match done {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        }
    }

    fn tell(step: &str) {
        println!("{step}");
    }

    fn by_options(setup: &Setup, args: &[&str]) -> Result<(), String> {
        let (administrator_rights, agreed) = match args {
            ["--administrator-rights"] => (true, false),
            ["--administrator-rights", "--delete-index"] => (true, true),
            ["--user-rights"] => (false, false),
            ["--user-rights", "--delete-index"] => (false, true),
            ["--remove", "--all"] => return remove(setup, true),
            ["--remove", "--keep"] => return remove(setup, false),
            ["--remove"] => return ask_and_remove(setup),
            _ => return Err(USAGE.into()),
        };
        if setup.found().index_goes(administrator_rights) && !agreed {
            return Err(format!("{WARNING}\nAdd --delete-index to go on."));
        }
        install(setup, administrator_rights)
    }

    fn install(setup: &Setup, administrator_rights: bool) -> Result<(), String> {
        setup.install(administrator_rights, &tell)?;
        missing().into_iter().for_each(tell);
        println!("{INSTALLED}");
        Ok(())
    }

    fn remove(setup: &Setup, all: bool) -> Result<(), String> {
        setup.remove(all, &tell)?;
        println!("{REMOVED}");
        Ok(())
    }

    /// One line typed by the user; empty at the end of the input.
    fn line(question: &str) -> String {
        print!("{question} ");
        let _ = io::stdout().flush();
        let mut answer = String::new();
        let _ = io::stdin().read_line(&mut answer);
        answer.trim().to_lowercase()
    }

    fn yes(question: &str) -> bool {
        matches!(line(&format!("{question} [y/N]")).as_str(), "y" | "yes")
    }

    fn ask(setup: &Setup) -> Result<(), String> {
        let found = setup.found();
        println!("{QUESTION}\n");
        for (n, (choice, means)) in [ADMINISTRATOR_RIGHTS, USER_RIGHTS].iter().enumerate() {
            println!("{}. {choice}\n   ({means})\n", n + 1);
        }
        if found.installed || found.older {
            println!("3. Remove CenterSearch\n");
        }
        let administrator_rights = match line("Number:").as_str() {
            "1" => true,
            "2" => false,
            "3" if found.installed || found.older => return ask_and_remove(setup),
            _ => return Err("Nothing was changed.".into()),
        };
        if found.index_goes(administrator_rights) && !yes(WARNING) {
            return Err("Nothing was changed.".into());
        }
        install(setup, administrator_rights)
    }

    fn ask_and_remove(setup: &Setup) -> Result<(), String> {
        let found = setup.found();
        if !found.installed && found.older {
            return match yes(OLDER_GOES) {
                true => remove(setup, true),
                false => Err("Nothing was changed.".into()),
            };
        }
        let all = yes(&delete_question(&setup.kept()));
        remove(setup, all)
    }

    fn delete_question(kept: &str) -> String {
        format!(
            "CenterSearch is removed. Also delete {kept} and all settings? Your own files are not touched."
        )
    }

    enum Page {
        Choose,
        /// The index goes: the user has to agree.
        Warn,
        AskRemove(String),
        Working(Receiver<Told>, String),
        Done(&'static str),
        Failed(String),
    }

    enum Told {
        Step(String),
        Ended(Result<(), String>),
    }

    struct Installer {
        setup: Arc<Setup>,
        found: Found,
        choice: Option<bool>,
        page: Page,
    }

    fn window(removing: bool) -> Result<(), String> {
        let setup = Setup::here();
        let size = [560.0, 380.0];
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("CenterSearch installer")
                .with_app_id("centersearch")
                .with_inner_size(size)
                .with_min_inner_size(size)
                .with_icon(egui::IconData {
                    rgba: ui_tray::icon::pixels(64),
                    width: 64,
                    height: 64,
                }),
            ..Default::default()
        };
        let made: eframe::AppCreator<'_> = Box::new(move |_| match setup {
            Ok(setup) => Ok(Box::new(Installer::new(setup, removing))),
            Err(why) => Ok(Box::new(Problem(why))),
        });
        eframe::run_native("CenterSearch installer", options, made).map_err(|e| {
            format!("The window could not be opened: {e}\nThe installer also works in a terminal.")
        })
    }

    /// Shown when there is nothing to install.
    struct Problem(String);

    impl eframe::App for Problem {
        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
            egui::CentralPanel::default().show_inside(ui, |ui| say::error(ui, &self.0));
        }
    }

    impl Installer {
        fn new(setup: Setup, removing: bool) -> Self {
            let found = setup.found();
            let page = match removing {
                true => Page::AskRemove(setup.kept()),
                false => Page::Choose,
            };
            Self {
                choice: found.administrator_rights,
                setup: Arc::new(setup),
                found,
                page,
            }
        }

        fn start(&mut self, ctx: &egui::Context, what: Work) {
            let (tell, told) = mpsc::channel();
            let (setup, ctx) = (self.setup.clone(), ctx.clone());
            thread::spawn(move || {
                let done = work(&setup, what, &|step| {
                    let _ = tell.send(Told::Step(step.to_owned()));
                    ctx.request_repaint();
                });
                let _ = tell.send(Told::Ended(done));
                ctx.request_repaint();
            });
            self.page = Page::Working(told, String::new());
        }

        /// Takes what the work told; its end opens the last page.
        fn take(&mut self) {
            let Page::Working(told, step) = &mut self.page else {
                return;
            };
            let mut ended = None;
            for t in told.try_iter() {
                match t {
                    Told::Step(s) => *step = s,
                    Told::Ended(done) => ended = Some(done),
                }
            }
            if let Some(done) = ended {
                self.found = self.setup.found();
                self.page = match done {
                    Err(why) => Page::Failed(why),
                    Ok(()) if self.found.installed => Page::Done(INSTALLED),
                    Ok(()) => Page::Done(REMOVED),
                };
            }
        }

        fn choose(&mut self, ui: &mut egui::Ui) {
            ui.heading(QUESTION);
            for (rights, (choice, means)) in [(true, ADMINISTRATOR_RIGHTS), (false, USER_RIGHTS)] {
                ui.add_space(10.0);
                let name = egui::RichText::new(choice).strong();
                ui.radio_value(&mut self.choice, Some(rights), name);
                ui.indent(choice, |ui| say::explanation(ui, means));
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                let install = ui.add_enabled(self.choice.is_some(), egui::Button::new("Install"));
                if let Some(administrator_rights) = self.choice.filter(|_| install.clicked()) {
                    if self.found.index_goes(administrator_rights) {
                        self.page = Page::Warn;
                    } else {
                        self.start(
                            ui.ctx(),
                            Work::Install {
                                administrator_rights,
                            },
                        );
                    }
                }
                if (self.found.installed || self.found.older)
                    && ui.button("Remove CenterSearch…").clicked()
                {
                    self.page = Page::AskRemove(self.setup.kept());
                }
            });
        }

        fn warn(&mut self, ui: &mut egui::Ui) {
            say::warning(ui, WARNING);
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if let Some(administrator_rights) =
                    self.choice.filter(|_| ui.button("Continue").clicked())
                {
                    self.start(
                        ui.ctx(),
                        Work::Install {
                            administrator_rights,
                        },
                    );
                }
                if ui.button("Back").clicked() {
                    self.page = Page::Choose;
                }
            });
        }

        fn ask_remove(&mut self, ui: &mut egui::Ui, kept: &str) {
            let older = !self.found.installed && self.found.older;
            let (question, answers): (_, &[(&str, bool)]) = if older {
                (OLDER_GOES.to_owned(), &[("Remove", true)])
            } else {
                let answers = &[
                    ("Remove and keep them", false),
                    ("Remove and delete them", true),
                ];
                (delete_question(kept), answers)
            };
            say::warning(ui, &question);
            ui.add_space(16.0);
            let mut chosen = None;
            ui.horizontal(|ui| {
                for &(answer, all) in answers {
                    if ui.button(answer).clicked() {
                        chosen = Some(all);
                    }
                }
                if ui.button("Back").clicked() {
                    self.page = Page::Choose;
                }
            });
            if let Some(all) = chosen {
                self.start(ui.ctx(), Work::Remove { all });
            }
        }

        fn done(&mut self, ui: &mut egui::Ui, said: &str) {
            ui.heading(said);
            if self.found.installed {
                for note in missing() {
                    say::warning(ui, note);
                }
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if self.found.installed && ui.button("Open CenterSearch").clicked() {
                    match self.setup.open() {
                        Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                        Err(e) => self.page = Page::Failed(format!("CenterSearch could not be opened: {e}. Open it from the applications menu.")),
                    }
                }
                if ui.button("Close").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        }
    }

    impl eframe::App for Installer {
        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
            self.take();
            egui::CentralPanel::default().show_inside(ui, |ui| match &self.page {
                Page::Choose => self.choose(ui),
                Page::Warn => self.warn(ui),
                Page::AskRemove(kept) => {
                    let kept = kept.clone();
                    self.ask_remove(ui, &kept);
                }
                Page::Working(_, step) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(step);
                    });
                }
                Page::Done(said) => {
                    let said = *said;
                    self.done(ui, said);
                }
                Page::Failed(why) => {
                    say::error(ui, why);
                    ui.add_space(16.0);
                    if ui.button("Back").clicked() {
                        self.page = Page::Choose;
                    }
                }
            });
        }
    }
}
