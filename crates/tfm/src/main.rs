//! tfm: a two-panel terminal file manager in the spirit of FAR.

mod app;
mod archives;
mod commands;
mod dialog;
mod draw;
mod draw_git;
mod format;
mod git;
mod git_tree;
mod images;
mod input;
mod link;
mod paint;
mod palette;
mod places;
mod remote;
mod servers;
mod transfer;
mod updates;

use app::{App, Effect};
use ratatui::DefaultTerminal;
use ratatui::crossterm::cursor::Show;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, Event, KeyEventKind,
};
#[cfg(not(windows))]
use ratatui::crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
#[cfg(not(windows))]
use ratatui::crossterm::style::Print;
use ratatui::crossterm::terminal::{
    BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, EnterAlternateScreen,
    LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use std::io::{self, Write, stdout};
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};
use tfm_core::update;

const USAGE: &str = "Usage: tfm [LEFT FOLDER] [RIGHT FOLDER]";

fn main() -> ExitCode {
    // ssh starts tfm to ask for a password.
    if let Some(code) = tfm_core::sftp::askpass::answer_if_asked() {
        return code;
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.first().and_then(|a| a.to_str()) {
        Some("-h" | "--help") => {
            println!("{USAGE}\n\nPress F1 in tfm for all commands and their keys.");
            return ExitCode::SUCCESS;
        }
        Some("-V" | "--version") => {
            println!("tfm {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ if args.len() > 2 => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
        _ => {}
    }
    match start(args.into_iter().map(PathBuf::from).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tfm: {e}");
            ExitCode::FAILURE
        }
    }
}

fn start(args: Vec<PathBuf>) -> io::Result<()> {
    let platform = tfm_core::platform::native();
    let cwd = std::env::current_dir()?;
    let folder = |i: usize| match args.get(i) {
        Some(p) => std::path::absolute(p),
        None => Ok(cwd.clone()),
    };
    let (left, right) = (folder(0)?, folder(1)?);
    let mut app = App::new(platform.clone(), &left, &right).map_err(|e| {
        let paths = format!("{} or {}", left.display(), right.display());
        io::Error::other(format!("can't open {paths}: {}", platform.explain_error(&left, &e)))
    })?;

    app.truecolour =
        cfg!(windows) || std::env::var("COLORTERM").is_ok_and(|c| c == "truecolor" || c == "24bit");
    // In a remote session, the keyboard in use isn't this computer's.
    app.watch_shift = std::env::var_os("SSH_CONNECTION").is_none();
    app.configure(tfm_core::config::default_path());
    app.start_updates(update::default_state_path(), update::now, update::fetch_latest);

    ignore_interrupts();
    // If tfm panics, ratatui restores the screen and then calls this hook for the rest.
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = input_modes_off();
        report(info);
    }));
    let mut terminal = ratatui::try_init()?;
    let result = input_modes_on().and_then(|()| run(&mut terminal, &mut app));
    app.images.forget();
    let _ = input_modes_off();
    ratatui::restore();
    if !app.jobs.is_empty() {
        println!("Cancelling running operations…");
        app.finish(Duration::from_secs(5));
    }
    if let Some(text) = result? {
        println!("{text}");
    }
    Ok(())
}

/// Asks the terminal to report pastes, the focus, the mouse, and Ctrl+I as something else than Tab.
fn input_modes_on() -> io::Result<()> {
    execute!(stdout(), EnableBracketedPaste, EnableFocusChange)?;
    // crossterm's EnableMouseCapture also reports every movement of the mouse, which tfm doesn't
    // use and which would be sent over the network in a remote session. This asks for clicks, the
    // wheel, and movement only while a button is held.
    #[cfg(not(windows))]
    return execute!(
        stdout(),
        Print("\x1b[?1002h\x1b[?1006h"),
        // Terminals that don't know this protocol ignore it. Windows always tells the two apart.
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    );
    #[cfg(windows)]
    return execute!(stdout(), event::EnableMouseCapture);
}

fn input_modes_off() -> io::Result<()> {
    #[cfg(not(windows))]
    execute!(stdout(), PopKeyboardEnhancementFlags)?;
    execute!(stdout(), DisableMouseCapture, DisableFocusChange, DisableBracketedPaste)
}

/// Ctrl+C during a command should end the command, not tfm. The signal goes to both, so tfm
/// needs a handler that does nothing. Ignoring the signal instead would be inherited by the command.
fn ignore_interrupts() {
    #[cfg(unix)]
    {
        extern "C" fn nothing(_: libc::c_int) {}
        let handler = nothing as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // SAFETY: the handler does nothing, so it is safe to run at any point.
        unsafe {
            libc::signal(libc::SIGINT, handler);
            libc::signal(libc::SIGQUIT, handler);
        }
    }
}

/// Returns what to tell the user after quitting.
fn run(terminal: &mut DefaultTerminal, app: &mut App) -> io::Result<Option<String>> {
    loop {
        if app.preview.is_some() || app.viewer.as_ref().is_some_and(|v| v.drawing.is_some()) {
            app.images.detect();
        }
        app.tick();
        // The terminal shows all changes at once, so that clearing doesn't flicker.
        execute!(stdout(), BeginSynchronizedUpdate)?;
        if app.update_images() {
            // Not `terminal.clear()`, which waits for the terminal to report the cursor. Emptying
            // ratatui's record of the screen makes it draw everything again.
            execute!(stdout(), Clear(ClearType::All))?;
            terminal.swap_buffers();
        }
        terminal.draw(|f| draw::draw(f, app))?;
        execute!(stdout(), EndSynchronizedUpdate)?;
        if !wait_for_event(app)? {
            continue;
        }
        let event = event::read()?;
        let effect = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => app.key(key),
            Event::Mouse(mouse) => app.mouse(mouse),
            Event::Paste(text) => {
                app.paste(&text);
                None
            }
            Event::FocusGained | Event::FocusLost => {
                app.focused = event == Event::FocusGained;
                app.update_shift();
                None
            }
            _ => None,
        };
        if effect.is_some() {
            // Pictures don't survive leaving tfm's screen.
            app.images.forget();
        }
        match effect {
            None => {}
            Some(Effect::Quit) => return Ok(None),
            Some(Effect::QuitWith(text)) => return Ok(Some(text)),
            Some(Effect::Update { title, command, program, version }) => {
                let folder = app.panel().path().display().to_string();
                on_normal_screen(terminal, || run_command(&folder, &title, command))?;
                app.reload();
                app.update_finished(version, update::version_of(&program));
            }
            Some(Effect::ShowOutput) => on_normal_screen(terminal, || {
                enable_raw_mode()?;
                wait_for_key()
            })?,
            Some(Effect::Run { title, command }) => {
                let folder = app.panel().path().display().to_string();
                on_normal_screen(terminal, || run_command(&folder, &title, command))?;
                app.reload();
            }
            Some(Effect::Git { title, commands, button }) => {
                let folder = app.panel().path().display().to_string();
                let mut ok = false;
                on_normal_screen(terminal, || {
                    println!("{folder}> {title}");
                    ok = run_all(commands)?;
                    Ok(())
                })?;
                app.reload();
                app.git_finished(button, ok);
            }
            Some(Effect::Edit(mut command)) => {
                let mut result = None;
                on_normal_screen(terminal, || {
                    print!("Waiting for the editor to close…");
                    stdout().flush()?;
                    result = Some(command.status());
                    print!("\r\x1b[2K");
                    stdout().flush()
                })?;
                app.reload();
                match result {
                    Some(Ok(s)) if !s.success() => {
                        app.notice = Some(format!("The editor ended with an error ({s})"));
                    }
                    Some(Err(e)) => app.notice = Some(format!("Can't start the editor: {e}")),
                    _ => {}
                }
            }
        }
    }
}

/// Returns whether there is an event. Returns early when Shift changes what the screen shows.
fn wait_for_event(app: &mut App) -> io::Result<bool> {
    const SHIFT_INTERVAL: Duration = Duration::from_millis(40);
    let end = Instant::now() + app.refresh_interval();
    loop {
        let mut wait = end.saturating_duration_since(Instant::now());
        if app.watches_shift() {
            wait = wait.min(SHIFT_INTERVAL);
        }
        if event::poll(wait)? {
            return Ok(true);
        }
        if app.update_shift() || Instant::now() >= end {
            return Ok(false);
        }
    }
}

/// Leaves tfm's screen for the terminal's normal one, runs `f`, and comes back.
fn on_normal_screen(
    terminal: &mut DefaultTerminal,
    f: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    input_modes_off()?;
    execute!(stdout(), LeaveAlternateScreen, Show)?;
    disable_raw_mode()?;
    let result = f();
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen)?;
    input_modes_on()?;
    terminal.clear()?;
    result
}

fn run_command(folder: &str, title: &str, mut command: Command) -> io::Result<()> {
    println!("{folder}> {title}");
    wait_after(&outcome(&mut command).err().unwrap_or_else(|| "Done".into()))
}

/// Runs commands until one fails, and then waits for a key. Returns whether all worked.
fn run_all(commands: Vec<Command>) -> io::Result<bool> {
    for mut command in commands {
        if let Err(problem) = outcome(&mut command) {
            wait_after(&problem)?;
            return Ok(false);
        }
    }
    Ok(true)
}

fn outcome(command: &mut Command) -> Result<(), String> {
    match command.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("Ended with {s}")),
        Err(e) => Err(format!("Can't run: {e}")),
    }
}

/// Lets the user read what a command wrote.
fn wait_after(outcome: &str) -> io::Result<()> {
    print!("\n\x1b[7m {outcome} · press any key \x1b[0m");
    stdout().flush()?;
    enable_raw_mode()?;
    // Keys typed while the command ran were meant for the command.
    while event::poll(Duration::ZERO)? {
        event::read()?;
    }
    wait_for_key()?;
    print!("\r\x1b[2K");
    stdout().flush()
}

fn wait_for_key() -> io::Result<()> {
    loop {
        if let Event::Key(k) = event::read()?
            && k.kind == KeyEventKind::Press
        {
            return Ok(());
        }
    }
}
