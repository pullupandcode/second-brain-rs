//! Command-line parsing and configuration generation (before runtime startup).

use std::io::{BufRead, Write};

use anyhow::{Context, bail};
use second_brain_rs::config::parse_config;

const TEMPLATE: &str = include_str!("../config.example.toml");
const USAGE: &str = "Usage:
  second-brain-rs --config <FILE>
  second-brain-rs config [--default | --lyt | --para] [--interactive | -i]

Print a configuration to stdout; redirect it to a file to save it.
Interactive mode asks about every field and creates config.toml in the current
directory (an existing file is never overwritten). Enter accepts the default.
Preset flags are mutually exclusive; --interactive can customize any preset.
Edit placeholder paths and JWT issuer settings before starting the server.
";

#[derive(Debug)]
pub(crate) enum Command {
    Serve(String),
    Generate { preset: Preset, interactive: bool },
    Help,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Preset {
    Default,
    Lyt,
    Para,
}

pub(crate) fn parse(args: impl IntoIterator<Item = String>) -> anyhow::Result<Command> {
    let mut args = args.into_iter();
    match args.next().as_deref() {
        Some("--help" | "-h") => {
            anyhow::ensure!(args.next().is_none(), "{USAGE}");
            Ok(Command::Help)
        }
        Some("--config") => {
            let path = args.next().context(USAGE)?;
            anyhow::ensure!(!path.starts_with('-') && args.next().is_none(), "{USAGE}");
            Ok(Command::Serve(path))
        }
        Some("config") => {
            let mut preset = None;
            let mut interactive = false;
            for arg in args {
                let selected = match arg.as_str() {
                    "--default" => Preset::Default,
                    "--lyt" => Preset::Lyt,
                    "--para" => Preset::Para,
                    "--interactive" | "-i" => {
                        anyhow::ensure!(!interactive, "interactive flag supplied twice");
                        interactive = true;
                        continue;
                    }
                    "--help" | "-h" => return Ok(Command::Help),
                    _ => bail!("unknown config option: {arg}\n{USAGE}"),
                };
                anyhow::ensure!(
                    preset.is_none(),
                    "choose only one of --default, --lyt, --para"
                );
                preset = Some(selected);
            }
            Ok(Command::Generate {
                preset: preset.unwrap_or(Preset::Default),
                interactive,
            })
        }
        _ => bail!("{USAGE}"),
    }
}

pub(crate) fn help() -> anyhow::Result<()> {
    std::io::stdout().lock().write_all(USAGE.as_bytes())?;
    Ok(())
}

fn template(preset: Preset) -> String {
    let framework = match preset {
        Preset::Default => return TEMPLATE.to_owned(),
        Preset::Lyt => "lyt",
        Preset::Para => "para",
    };
    let source = TEMPLATE.replace(
        "_meta/framework.yaml",
        &format!("_meta/framework.{framework}.yaml"),
    );
    format!(
        "# {framework} preset. After starting the server, call the admin MCP tool:\n# framework_init with {{\"framework\":\"{framework}\"}} (create mode).\n# This creates the framework layout schema at the configured schema_path.\n{source}"
    )
}

pub(crate) fn generate(preset: Preset, interactive: bool) -> anyhow::Result<()> {
    let source = template(preset);
    if interactive {
        // Check before prompting, then use create_new to also guard against races.
        anyhow::ensure!(
            !std::path::Path::new("config.toml").try_exists()?,
            "config.toml already exists; run in a different directory"
        );
        let source = interview(
            &source,
            &mut std::io::stdin().lock(),
            &mut std::io::stderr().lock(),
        )?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open("config.toml")
            .context("could not create config.toml (existing files are never overwritten)")?;
        file.write_all(source.as_bytes())?;
        writeln!(std::io::stderr().lock(), "Created config.toml")?;
    } else {
        parse_config(&source)?;
        std::io::stdout().lock().write_all(source.as_bytes())?;
    }
    Ok(())
}

fn interview(
    source: &str,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> anyhow::Result<String> {
    writeln!(
        output,
        "Enter accepts the default. Strings: type plain text; arrays: use TOML, e.g. [\"one\", \"two\"].\nOptional paths: Enter leaves the runtime-derived default; type a path to override it."
    )?;
    let mut lines: Vec<String> = source.lines().map(str::to_owned).collect();
    let mut section = String::new();
    let mut skip_until = 0;
    for index in 0..lines.len() {
        if index < skip_until {
            continue;
        }
        let line = lines.get(index).context("missing template line")?.trim();
        if line.starts_with('[') {
            line.trim_matches(['[', ']']).clone_into(&mut section);
            continue;
        }
        let optional = line.starts_with("# sqlite_path =") || line.starts_with("# archive_path =");
        let assignment = if optional {
            line.trim_start_matches("# ")
        } else {
            line
        };
        if assignment.starts_with('#') {
            continue;
        }
        let Some((key, _)) = assignment.split_once('=') else {
            continue;
        };
        let key = key.trim().to_owned();
        let (parsed, end) = read_assignment(assignment, &lines, index + 1)?;
        skip_until = end;
        let default = parsed.get(&key).context("missing template value")?;
        let label = if section.is_empty() {
            key.clone()
        } else {
            format!("{section}.{key}")
        };
        let display = if optional {
            "automatic".to_owned()
        } else {
            default.to_string()
        };
        loop {
            write!(output, "{label} [{display}]: ")?;
            output.flush()?;
            let mut answer = String::new();
            anyhow::ensure!(
                input.read_line(&mut answer)? != 0,
                "input ended while asking {label}; config.toml was not created"
            );
            let answer = answer.trim();
            if answer.is_empty() {
                break;
            }
            let value = if default.is_str() {
                toml::Value::String(answer.to_owned())
            } else {
                match toml::from_str::<toml::Table>(&format!("value = {answer}")) {
                    Ok(mut table) if table.len() == 1 => match table.remove("value") {
                        Some(value) if value.type_str() == default.type_str() => value,
                        _ => {
                            writeln!(output, "Expected a {}.", default.type_str())?;
                            continue;
                        }
                    },
                    _ => {
                        writeln!(output, "Expected a TOML {}.", default.type_str())?;
                        continue;
                    }
                }
            };
            let span = lines
                .get_mut(index..end)
                .context("missing template lines")?;
            let previous = span.to_vec();
            span.fill(String::new());
            *span.first_mut().context("missing template line")? = format!("{key} = {value}");
            let candidate = format!("{}\n", lines.join("\n"));
            match parse_config(&candidate) {
                Ok(_) => break,
                Err(error) => {
                    lines
                        .get_mut(index..end)
                        .context("missing template lines")?
                        .clone_from_slice(&previous);
                    writeln!(output, "{error}; try again.")?;
                }
            }
        }
    }
    let result = format!("{}\n", lines.join("\n"));
    parse_config(&result)?;
    Ok(result)
}

// Collect multiline TOML arrays while retaining the original commented template.
fn read_assignment(
    assignment: &str,
    lines: &[String],
    mut end: usize,
) -> anyhow::Result<(toml::Table, usize)> {
    let mut assignment = assignment.to_owned();
    loop {
        match toml::from_str(&assignment) {
            Ok(table) => return Ok((table, end)),
            Err(error) => {
                let Some(next) = lines.get(end) else {
                    return Err(error.into());
                };
                assignment.push('\n');
                assignment.push_str(next);
                end += 1;
            }
        }
    }
}
