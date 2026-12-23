//! The argument parser of `fsf`: a table of commands and options, a reader
//! that turns a command line into [`Matches`], and the help and error texts
//! made from the same table.
//!
//! It replaced the `clap` crate (docs/phases/dependencies-plan.md, step
//! 1.11) and keeps the rules that command line had, pinned by
//! `tests/args.rs`:
//!
//! * `--name value` and `--name=value`; `-n value`, `-nvalue` and
//!   `-n=value`. Short flags bundle (`-rq`), and the last letter of a
//!   bundle may take a value.
//! * An argument that starts with `-` is never taken as the value of the
//!   option before it (write `--name=-value`). A single `-` is a value.
//! * `--` ends the options: everything after it is positional.
//! * Names are exact: no abbreviations, case-sensitive.
//! * Options may stand before, between and after positional arguments.
//!   The program's options are accepted on both sides of the subcommand.
//! * Arguments are read left to right; the first help or version option
//!   or the first error decides. Missing arguments are reported only for a
//!   line that was read to its end.
//! * Arguments must be Unicode (UTF-8 on Unix, UTF-16 without unpaired
//!   surrogates on Windows).
//!
//! Values are kept as text. What they mean, and whether they are valid, is
//! the business of the code that asks for them (`cli.rs`).

use std::ffi::OsString;
use std::fmt;
use std::io::Write;

/// What an option does when it is met.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// A switch without a value. Repeating it changes nothing.
    Flag,
    /// A switch that is counted (`-vvv`).
    Count,
    /// Takes a value; of several occurrences the last one counts.
    Last,
    /// Takes a value; a second occurrence on the same side of the
    /// subcommand is an error.
    Once,
    /// Takes a value; every occurrence is kept, in order.
    Append,
    /// Prints the help of the command it is given to.
    Help,
    /// Prints the program's version.
    Version,
}

impl Action {
    /// Whether the option takes a value.
    pub fn takes_value(self) -> bool {
        matches!(self, Action::Last | Action::Once | Action::Append)
    }
}

/// One option of a command.
#[derive(Debug, Clone, Copy)]
pub struct Opt {
    /// Name after `--`. Also the key [`Matches`] is asked with.
    pub long: &'static str,
    /// Letter after `-`, if the option has a short form.
    pub short: Option<char>,
    /// What the option does.
    pub action: Action,
    /// Name of the value in help texts (`N`, `SIZE`); empty for switches.
    pub value: &'static str,
    /// What applies when the option is not given, for the help text.
    pub default: Option<&'static str>,
    /// One-line description.
    pub help: &'static str,
}

impl Opt {
    /// `--name <VALUE>`, as help and error texts show the option.
    pub fn display(&self) -> String {
        match self.action {
            Action::Count => format!("--{}...", self.long),
            a if a.takes_value() => format!("--{} <{}>", self.long, self.value),
            _ => format!("--{}", self.long),
        }
    }
}

/// One positional argument of a command. All are required.
#[derive(Debug, Clone, Copy)]
pub struct Positional {
    /// Name in help texts, upper case (`URL`).
    pub name: &'static str,
    /// One or more values instead of exactly one. Only the last
    /// positional of a command may say so.
    pub many: bool,
    /// One-line description.
    pub help: &'static str,
}

impl Positional {
    fn display(&self) -> String {
        if self.many {
            format!("<{}>...", self.name)
        } else {
            format!("<{}>", self.name)
        }
    }
}

/// One subcommand.
#[derive(Debug, Clone, Copy)]
pub struct Command {
    /// The word that selects it.
    pub name: &'static str,
    /// One-line description.
    pub about: &'static str,
    /// Every option it accepts, in the order of its help text.
    pub options: &'static [Opt],
    /// Its positional arguments, in order.
    pub positionals: &'static [Positional],
}

/// The program: its own options and its subcommands. A subcommand is
/// required; `help [COMMAND]` is built in.
#[derive(Debug, Clone, Copy)]
pub struct Program {
    /// Name in usage lines and messages.
    pub name: &'static str,
    /// Version printed by the [`Action::Version`] option.
    pub version: &'static str,
    /// First line of the help.
    pub about: &'static str,
    /// Text after the program's help.
    pub after_help: &'static str,
    /// Options accepted before the subcommand.
    pub options: &'static [Opt],
    /// The subcommands.
    pub commands: &'static [Command],
}

/// Name of the built-in subcommand that prints help.
pub const HELP_COMMAND: &str = "help";
const HELP_ABOUT: &str = "Print this message or the help of the given subcommand";

/// Why a command line was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageKind {
    /// An option the command does not have.
    UnknownOption,
    /// A subcommand that does not exist.
    UnknownCommand,
    /// An option that takes a value was given none.
    MissingValue,
    /// A switch was given a value (`--json=1`).
    UnexpectedValue,
    /// An [`Action::Once`] option was given twice.
    Repeated,
    /// A required positional argument is missing.
    MissingArgument,
    /// More positional arguments than the command takes.
    UnexpectedArgument,
    /// No subcommand.
    MissingCommand,
    /// An argument is not Unicode.
    NotUnicode,
}

/// What kind of outcome a [`Stop`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopKind {
    /// Help was asked for: stdout, exit code 0.
    Help,
    /// The version was asked for: stdout, exit code 0.
    Version,
    /// No arguments at all: the help on stderr, exit code 2.
    NoArguments,
    /// A usage error: stderr, exit code 2.
    Usage(UsageKind),
}

/// A command line that does not yield a command to run: help, version or a
/// usage error, with the complete text to print.
#[derive(Debug, Clone)]
pub struct Stop {
    kind: StopKind,
    text: String,
}

impl Stop {
    /// What kind of outcome this is.
    pub fn kind(&self) -> StopKind {
        self.kind
    }

    /// Whether the text belongs on stderr.
    pub fn is_error(&self) -> bool {
        !matches!(self.kind, StopKind::Help | StopKind::Version)
    }

    /// The process exit code: 0 for help and version, 2 otherwise.
    pub fn exit_code(&self) -> i32 {
        if self.is_error() { 2 } else { 0 }
    }

    /// The complete text, ending in a newline.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Write the text to stdout (help, version) or stderr (errors).
    pub fn print(&self) -> std::io::Result<()> {
        if self.is_error() {
            std::io::stderr().lock().write_all(self.text.as_bytes())
        } else {
            let mut out = std::io::stdout().lock();
            out.write_all(self.text.as_bytes())?;
            out.flush()
        }
    }
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text.trim_end())
    }
}

/// One occurrence of an option.
#[derive(Debug, Clone)]
struct Seen {
    long: &'static str,
    value: Option<String>,
}

/// A command line that was read: the subcommand, the options given before
/// and after it, and its positional arguments.
#[derive(Debug, Clone)]
pub struct Matches {
    /// The subcommand.
    pub command: &'static Command,
    before: Vec<Seen>,
    after: Vec<Seen>,
    positionals: Vec<String>,
}

impl Matches {
    fn seen<'a, 'n>(
        side: &'a [Seen],
        long: &'n str,
    ) -> impl Iterator<Item = &'a Seen> + use<'a, 'n> {
        side.iter().filter(move |s| s.long == long)
    }

    /// Whether the switch `long` was given, on either side of the
    /// subcommand.
    pub fn flag(&self, long: &str) -> bool {
        self.count(long) > 0
    }

    /// How often `long` was given. Occurrences after the subcommand
    /// replace those before it; the two sides are not added up (the rule
    /// the command line had with clap, whose global arguments did the
    /// same).
    pub fn count(&self, long: &str) -> usize {
        match Self::seen(&self.after, long).count() {
            0 => Self::seen(&self.before, long).count(),
            n => n,
        }
    }

    /// The value of `long`: the last one given after the subcommand, else
    /// the last one given before it.
    pub fn value(&self, long: &str) -> Option<&str> {
        Self::seen(&self.after, long)
            .last()
            .or_else(|| Self::seen(&self.before, long).last())
            .and_then(|s| s.value.as_deref())
    }

    /// Every value of `long`, those before the subcommand first.
    pub fn values(&self, long: &str) -> Vec<&str> {
        Self::seen(&self.before, long)
            .chain(Self::seen(&self.after, long))
            .filter_map(|s| s.value.as_deref())
            .collect()
    }

    /// The positional arguments of the subcommand.
    pub fn positionals(&self) -> &[String] {
        &self.positionals
    }

    /// The positional argument at `index`, or the empty string. The parser
    /// has checked the number of positionals against the command's table.
    pub fn positional(&self, index: usize) -> &str {
        self.positionals.get(index).map_or("", String::as_str)
    }
}

/// The command the reader is in, for usage lines and hints.
#[derive(Clone, Copy)]
enum Scope {
    Program,
    Command(&'static Command),
    Help,
}

impl Program {
    /// The subcommand called `name`.
    pub fn command(&self, name: &str) -> Option<&'static Command> {
        self.commands.iter().find(|c| c.name == name)
    }

    /// Read a command line (without the program's own name).
    pub fn parse<I>(&self, args: I) -> Result<Matches, Stop>
    where
        I: IntoIterator<Item = OsString>,
    {
        Reader {
            program: self,
            args: args.into_iter(),
            scope: Scope::Program,
            before: Vec::new(),
            after: Vec::new(),
            positionals: Vec::new(),
            only_positionals: false,
            any: false,
        }
        .run()
    }

    /// The help text of the program.
    pub fn help(&self) -> String {
        let mut s = format!(
            "{}\n\n{}\n\nCommands:\n",
            self.about,
            self.usage(Scope::Program)
        );
        let names = self
            .commands
            .iter()
            .map(|c| (c.name, c.about))
            .chain([(HELP_COMMAND, HELP_ABOUT)]);
        let rows: Vec<(String, String)> =
            names.map(|(n, a)| (n.to_owned(), a.to_owned())).collect();
        table(&mut s, &rows);
        s.push_str("\nOptions:\n");
        table(&mut s, &option_rows(self.options));
        if !self.after_help.is_empty() {
            s.push('\n');
            s.push_str(self.after_help);
            s.push('\n');
        }
        s
    }

    /// The help text of one subcommand.
    pub fn command_help(&self, command: &Command) -> String {
        let mut s = format!(
            "{}\n\n{}\n",
            command.about,
            self.usage_of(command.name, command.options, command.positionals)
        );
        if !command.positionals.is_empty() {
            s.push_str("\nArguments:\n");
            let rows: Vec<(String, String)> = command
                .positionals
                .iter()
                .map(|p| (p.display(), p.help.to_owned()))
                .collect();
            table(&mut s, &rows);
        }
        if !command.options.is_empty() {
            s.push_str("\nOptions:\n");
            table(&mut s, &option_rows(command.options));
        }
        s
    }

    fn help_help(&self) -> String {
        let mut s = format!(
            "{HELP_ABOUT}\n\n{}\n\nArguments:\n",
            self.usage(Scope::Help)
        );
        table(
            &mut s,
            &[(
                "[COMMAND]".to_owned(),
                "Print the help of this subcommand".to_owned(),
            )],
        );
        s
    }

    fn usage_of(&self, command: &str, options: &[Opt], positionals: &[Positional]) -> String {
        let mut s = format!("Usage: {} {command}", self.name);
        if !options.is_empty() {
            s.push_str(" [OPTIONS]");
        }
        for p in positionals {
            s.push(' ');
            s.push_str(&p.display());
        }
        s
    }

    fn usage(&self, scope: Scope) -> String {
        match scope {
            Scope::Program => format!("Usage: {} [OPTIONS] <COMMAND>", self.name),
            Scope::Help => format!("Usage: {} {HELP_COMMAND} [COMMAND]", self.name),
            Scope::Command(c) => self.usage_of(c.name, c.options, c.positionals),
        }
    }

    /// A usage error: what is wrong (naming the argument), any hint lines,
    /// the usage line of the command and where its help is.
    fn error(&self, scope: Scope, kind: UsageKind, message: &str, hints: &[String]) -> Stop {
        let mut text = format!("{}: error: {message}\n", self.name);
        for h in hints {
            text.push_str(&format!("  hint: {h}\n"));
        }
        let help = match scope {
            Scope::Program => format!("{} --help", self.name),
            Scope::Help => format!("{} {HELP_COMMAND} {HELP_COMMAND}", self.name),
            Scope::Command(c) => format!("{} {} --help", self.name, c.name),
        };
        text.push_str(&format!(
            "\n{}\n\nFor more information, try '{help}'.\n",
            self.usage(scope)
        ));
        Stop {
            kind: StopKind::Usage(kind),
            text,
        }
    }
}

/// The option column and the description column of an options table.
fn option_rows(options: &[Opt]) -> Vec<(String, String)> {
    options
        .iter()
        .map(|o| {
            let short = match o.short {
                Some(c) => format!("-{c}, "),
                None => "    ".to_owned(),
            };
            let help = match o.default {
                Some(d) => format!("{} [default: {d}]", o.help),
                None => o.help.to_owned(),
            };
            (format!("{short}{}", o.display()), help)
        })
        .collect()
}

/// Two aligned columns, indented by two spaces.
fn table(out: &mut String, rows: &[(String, String)]) {
    let width = rows
        .iter()
        .map(|(l, _)| l.chars().count())
        .max()
        .unwrap_or(0);
    for (left, right) in rows {
        let pad = width.saturating_sub(left.chars().count());
        out.push_str(&format!("  {left}{}  {right}\n", " ".repeat(pad)));
    }
}

/// Edit distance (insertions, deletions, substitutions).
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = i;
        let mut left = i + 1;
        let mut next = Vec::with_capacity(row.len());
        next.push(left);
        for (cb, &up) in b.iter().zip(row.iter().skip(1)) {
            let cost = usize::from(ca != *cb);
            left = (diagonal + cost).min(up + 1).min(left + 1);
            next.push(left);
            diagonal = up;
        }
        row = next;
    }
    row.last().copied().unwrap_or(0)
}

/// The name among `names` that `given` most likely stands for: the one it
/// abbreviates, if there is exactly one, else the closest within two
/// edits.
fn similar<'a>(given: &str, names: impl Iterator<Item = &'a str> + Clone) -> Option<&'a str> {
    if given.is_empty() {
        return None;
    }
    let mut prefixed = names.clone().filter(|n| n.starts_with(given));
    if let (Some(one), None) = (prefixed.next(), prefixed.next()) {
        return Some(one);
    }
    names
        .map(|n| (distance(given, n), n))
        .filter(|(d, n)| *d <= 2 && *d < n.chars().count())
        .min_by_key(|(d, _)| *d)
        .map(|(_, n)| n)
}

struct Reader<'p, I> {
    program: &'p Program,
    args: I,
    scope: Scope,
    before: Vec<Seen>,
    after: Vec<Seen>,
    positionals: Vec<String>,
    /// `--` was met.
    only_positionals: bool,
    /// At least one argument was read.
    any: bool,
}

impl<I: Iterator<Item = OsString>> Reader<'_, I> {
    fn options(&self) -> &'static [Opt] {
        match self.scope {
            Scope::Program => self.program.options,
            Scope::Command(c) => c.options,
            Scope::Help => &[],
        }
    }

    fn fail<T>(&self, kind: UsageKind, message: &str, hints: &[String]) -> Result<T, Stop> {
        Err(self.program.error(self.scope, kind, message, hints))
    }

    /// The next argument as text.
    fn next_arg(&mut self) -> Result<Option<String>, Stop> {
        let Some(raw) = self.args.next() else {
            return Ok(None);
        };
        self.any = true;
        match raw.into_string() {
            Ok(s) => Ok(Some(s)),
            Err(raw) => self.fail(
                UsageKind::NotUnicode,
                &format!(
                    "argument {:?} is not valid Unicode",
                    raw.to_string_lossy().into_owned()
                ),
                &[],
            ),
        }
    }

    fn run(mut self) -> Result<Matches, Stop> {
        while let Some(arg) = self.next_arg()? {
            if self.only_positionals {
                self.positional(arg)?;
            } else if arg == "--" {
                self.only_positionals = true;
            } else if let Some(body) = arg.strip_prefix("--") {
                self.long(&arg, body)?;
            } else if let Some(body) = arg.strip_prefix('-').filter(|b| !b.is_empty()) {
                self.shorts(body)?;
            } else {
                self.positional(arg)?;
            }
        }
        let command = match self.scope {
            Scope::Command(c) => c,
            _ if !self.any => {
                return Err(Stop {
                    kind: StopKind::NoArguments,
                    text: self.program.help(),
                });
            }
            _ => {
                let names: Vec<&str> = self.program.commands.iter().map(|c| c.name).collect();
                return self.fail(
                    UsageKind::MissingCommand,
                    "a subcommand is required",
                    &[format!("subcommands: {}, {HELP_COMMAND}", names.join(", "))],
                );
            }
        };
        let missing: Vec<String> = command
            .positionals
            .iter()
            .skip(self.positionals.len())
            .map(Positional::display)
            .collect();
        if !missing.is_empty() {
            return self.fail(
                UsageKind::MissingArgument,
                &format!("missing argument {}", missing.join(" ")),
                &[],
            );
        }
        Ok(Matches {
            command,
            before: self.before,
            after: self.after,
            positionals: self.positionals,
        })
    }

    fn unknown_option<T>(
        &self,
        shown: &str,
        long: Option<&str>,
        short: Option<char>,
    ) -> Result<T, Stop> {
        let mut hints = Vec::new();
        let longs = self.options().iter().map(|o| o.long);
        if let Some(s) = long.and_then(|l| similar(l, longs)) {
            hints.push(format!("a similar option exists: '--{s}'"));
        }
        let takes_positionals = match self.scope {
            Scope::Program => false,
            Scope::Command(c) => !c.positionals.is_empty(),
            Scope::Help => false,
        };
        if takes_positionals {
            hints.push(format!(
                "to pass '{shown}' as an argument, put it after '--'"
            ));
        }
        if let Scope::Program = self.scope {
            let owners: Vec<&str> = self
                .program
                .commands
                .iter()
                .filter(|c| {
                    c.options
                        .iter()
                        .any(|o| long == Some(o.long) || (short.is_some() && short == o.short))
                })
                .map(|c| c.name)
                .collect();
            if !owners.is_empty() {
                hints.push(format!(
                    "'{shown}' is an option of the subcommand {}: put it after the subcommand",
                    owners.join(", ")
                ));
            }
        }
        self.fail(
            UsageKind::UnknownOption,
            &format!("unexpected argument '{shown}'"),
            &hints,
        )
    }

    /// `--name` or `--name=value`.
    fn long(&mut self, arg: &str, body: &str) -> Result<(), Stop> {
        let (name, attached) = match body.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (body, None),
        };
        let Some(opt) = self.options().iter().find(|o| o.long == name) else {
            return self.unknown_option(&format!("--{name}"), Some(name), None);
        };
        if opt.action.takes_value() {
            let value = match attached {
                Some(v) => v.to_owned(),
                None => self.value_of(opt)?,
            };
            return self.store(opt, Some(value));
        }
        if let Some(v) = attached {
            return self.fail(
                UsageKind::UnexpectedValue,
                &format!("unexpected value '{v}' in '{arg}': '--{name}' takes no value"),
                &[],
            );
        }
        self.switch(opt)
    }

    /// `-abc`: switches, and at most one option with a value, which takes
    /// the rest of the argument (`-j4`, `-j=4`) or the next one.
    fn shorts(&mut self, body: &str) -> Result<(), Stop> {
        for (at, letter) in body.char_indices() {
            let Some(opt) = self.options().iter().find(|o| o.short == Some(letter)) else {
                return self.unknown_option(&format!("-{letter}"), None, Some(letter));
            };
            if !opt.action.takes_value() {
                self.switch(opt)?;
                continue;
            }
            let rest = body.get(at + letter.len_utf8()..).unwrap_or("");
            let value = if rest.is_empty() {
                self.value_of(opt)?
            } else {
                rest.strip_prefix('=').unwrap_or(rest).to_owned()
            };
            return self.store(opt, Some(value));
        }
        Ok(())
    }

    /// The next argument as the value of `opt`. An argument that starts
    /// with `-` (other than `-` itself) is not a value.
    fn value_of(&mut self, opt: &Opt) -> Result<String, Stop> {
        let shown = opt.display();
        match self.next_arg()? {
            Some(v) if v == "-" || !v.starts_with('-') => Ok(v),
            Some(v) => self.fail(
                UsageKind::MissingValue,
                &format!("'{shown}' needs a value, but '{v}' follows"),
                &[format!(
                    "for a value that starts with '-', write '--{}={v}'",
                    opt.long
                )],
            ),
            None => self.fail(
                UsageKind::MissingValue,
                &format!("'{shown}' needs a value"),
                &[],
            ),
        }
    }

    fn switch(&mut self, opt: &'static Opt) -> Result<(), Stop> {
        match opt.action {
            Action::Help => Err(Stop {
                kind: StopKind::Help,
                text: match self.scope {
                    Scope::Command(c) => self.program.command_help(c),
                    _ => self.program.help(),
                },
            }),
            Action::Version => Err(Stop {
                kind: StopKind::Version,
                text: format!("{} {}\n", self.program.name, self.program.version),
            }),
            _ => self.store(opt, None),
        }
    }

    fn store(&mut self, opt: &'static Opt, value: Option<String>) -> Result<(), Stop> {
        let in_command = matches!(self.scope, Scope::Command(_));
        let side = if in_command {
            &self.after
        } else {
            &self.before
        };
        if opt.action == Action::Once && side.iter().any(|s| s.long == opt.long) {
            return self.fail(
                UsageKind::Repeated,
                &format!("'{}' cannot be used more than once", opt.display()),
                &[],
            );
        }
        let seen = Seen {
            long: opt.long,
            value,
        };
        if in_command {
            self.after.push(seen);
        } else {
            self.before.push(seen);
        }
        Ok(())
    }

    fn positional(&mut self, arg: String) -> Result<(), Stop> {
        match self.scope {
            Scope::Command(c) => {
                let fits = match c.positionals.get(self.positionals.len()) {
                    Some(_) => true,
                    None => c.positionals.last().is_some_and(|p| p.many),
                };
                if !fits {
                    return self.fail(
                        UsageKind::UnexpectedArgument,
                        &format!("unexpected argument '{arg}'"),
                        &[],
                    );
                }
                self.positionals.push(arg);
                Ok(())
            }
            // After `--` nothing selects a subcommand.
            Scope::Program if self.only_positionals => self.fail(
                UsageKind::UnexpectedArgument,
                &format!("unexpected argument '{arg}'"),
                &["the subcommand comes before '--'".to_owned()],
            ),
            Scope::Program if arg == HELP_COMMAND => self.help_command(),
            Scope::Program => match self.program.command(&arg) {
                Some(c) => {
                    self.scope = Scope::Command(c);
                    Ok(())
                }
                None => self.unknown_command(&arg),
            },
            Scope::Help => self.unknown_command(&arg),
        }
    }

    fn unknown_command<T>(&self, arg: &str) -> Result<T, Stop> {
        let names = self
            .program
            .commands
            .iter()
            .map(|c| c.name)
            .chain([HELP_COMMAND]);
        let hints: Vec<String> = similar(arg, names)
            .map(|s| format!("a similar subcommand exists: '{s}'"))
            .into_iter()
            .collect();
        self.fail(
            UsageKind::UnknownCommand,
            &format!("unrecognized subcommand '{arg}'"),
            &hints,
        )
    }

    /// `help`, `help COMMAND` and `help help`. Whatever follows `help` is
    /// read as a subcommand name, options included.
    fn help_command<T>(&mut self) -> Result<T, Stop> {
        self.scope = Scope::Help;
        let Some(name) = self.next_arg()? else {
            return Err(Stop {
                kind: StopKind::Help,
                text: self.program.help(),
            });
        };
        let text = if name == HELP_COMMAND {
            self.program.help_help()
        } else if let Some(c) = self.program.command(&name) {
            self.program.command_help(c)
        } else {
            return self.unknown_command(&name);
        };
        if let Some(extra) = self.next_arg()? {
            return self.unknown_command(&extra);
        }
        Err(Stop {
            kind: StopKind::Help,
            text,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: none
    // Our own rule for "did you mean": the edit distance it rests on.
    #[test]
    fn edit_distance() {
        assert_eq!(distance("", ""), 0);
        assert_eq!(distance("abc", ""), 3);
        assert_eq!(distance("", "abc"), 3);
        assert_eq!(distance("json", "json"), 0);
        assert_eq!(distance("jsno", "json"), 2);
        assert_eq!(distance("kitten", "sitting"), 3);
        assert_eq!(distance("ls", "rm"), 2);
    }

    // spec: none
    // Our own rule for "did you mean": a unique abbreviation, else the
    // closest name within two edits; never a name that shares nothing.
    #[test]
    fn similar_names() {
        let names = ["json", "jobs", "record", "recursive", "long"];
        let find = |g: &str| similar(g, names.iter().copied());
        assert_eq!(find("jso"), Some("json"));
        assert_eq!(find("reco"), Some("record"));
        // Two names start with it and neither is within two edits.
        assert_eq!(find("rec"), None);
        assert_eq!(find("jsno"), Some("json"));
        assert_eq!(find("lon"), Some("long"));
        assert_eq!(find("xy"), None);
        assert_eq!(find(""), None);
    }
}
