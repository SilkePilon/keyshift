//! Command-line interface, also used by the GNOME Shell extension.

use crate::model::{Mode, Store, Tool};
use crate::switcher::{self, Target};
use std::process::ExitCode;

const HELP: &str = "\
Keyshift — switch Claude Code and Codex between subscription and API keys

Usage:
  keyshift                         Open the app
  keyshift status [--json]         Show what each tool is using
  keyshift list                    List saved API keys
  keyshift use <TOOL> <TARGET>     Switch a tool
                                   TOOL:   claude | codex
                                   TARGET: subscription | <key name or id>
  keyshift add <TOOL> <NAME> [--base-url URL] [--bearer]
                                   Save a key read from stdin
  keyshift remove <TOOL> <KEY>     Delete a saved key
  keyshift usage                   Show subscription usage and API credit
  keyshift auto                    Apply auto-switch rules once (run by the timer)
  keyshift currency usd|eur        Show credit in dollars or euros
  keyshift credit <TOOL> <KEY> <BALANCE|off>
                                   Track remaining credit; admin key from stdin
                                   (omit stdin to keep the saved admin key)
  keyshift --version | --help
";

/// Returns `Some(exit code)` if the arguments were a CLI command,
/// `None` to launch the GUI.
pub fn run(args: &[String]) -> Option<ExitCode> {
    let first = args.first()?.as_str();
    let code = match first {
        "-h" | "--help" | "help" => {
            print!("{HELP}");
            Ok(())
        }
        "-V" | "--version" => {
            println!("keyshift {}", crate::VERSION);
            Ok(())
        }
        "status" => status(args.get(1).is_some_and(|a| a == "--json")),
        "list" => list(),
        "use" => match (args.get(1), args.get(2)) {
            (Some(tool), Some(target)) => use_cmd(tool, target),
            _ => Err(anyhow::anyhow!(
                "usage: keyshift use <claude|codex> <subscription|KEY>"
            )),
        },
        "add" => add(&args[1..]),
        "usage" => usage_cmd(),
        "currency" => currency_cmd(args.get(1).map(String::as_str)),
        "credit" => credit_cmd(&args[1..]),
        "auto" => futures_lite::future::block_on(crate::auto::run(true)).map(|notes| {
            for n in notes {
                println!("{n}");
            }
        }),
        "remove" | "rm" => match (args.get(1), args.get(2)) {
            (Some(tool), Some(key)) => remove(tool, key),
            _ => Err(anyhow::anyhow!(
                "usage: keyshift remove <claude|codex> <KEY>"
            )),
        },
        // GApplication flags and anything else go to the GUI.
        s if s.starts_with("--gapplication") => return None,
        other => Err(anyhow::anyhow!(
            "unknown command “{other}”. See keyshift --help"
        )),
    };
    Some(match code {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("keyshift: {e:#}");
            ExitCode::FAILURE
        }
    })
}

fn describe(tool: Tool, store: &Store) -> String {
    let st = switcher::status(tool, store);
    let mode = match &st.mode {
        Mode::Subscription {
            signed_in: true,
            plan,
        } => format!(
            "subscription{}",
            plan.as_deref()
                .map(|p| format!(" ({})", switcher::plan_label(p)))
                .unwrap_or_default()
        ),
        Mode::Subscription {
            signed_in: false, ..
        } => "subscription (not signed in)".into(),
        Mode::Profile(id) => store
            .get(id)
            .map(|p| format!("API key “{}” {}", p.name, p.masked()))
            .unwrap_or_else(|| "API key".into()),
        Mode::External => "API key (not managed by Keyshift)".into(),
    };
    let missing = if st.installed {
        ""
    } else {
        "  [not installed]"
    };
    format!("{:<12} {mode}{missing}", tool.name())
}

fn status(json: bool) -> anyhow::Result<()> {
    let store = Store::load()?;
    if json {
        println!("{}", switcher::status_json(&store));
    } else {
        for tool in Tool::ALL {
            println!("{}", describe(tool, &store));
        }
    }
    Ok(())
}

fn list() -> anyhow::Result<()> {
    let store = Store::load()?;
    for tool in Tool::ALL {
        println!("{}:", tool.name());
        let mut any = false;
        for p in store.for_tool(tool) {
            any = true;
            let url = p
                .base_url
                .as_deref()
                .map(|u| format!("  → {u}"))
                .unwrap_or_default();
            println!("  {:<10} {:<24} {}{url}", p.id, p.name, p.masked());
        }
        if !any {
            println!("  (no keys)");
        }
    }
    Ok(())
}

fn parse_tool(tool: &str) -> anyhow::Result<Tool> {
    Tool::from_id(&tool.to_ascii_lowercase())
        .ok_or_else(|| anyhow::anyhow!("unknown tool “{tool}” (claude or codex)"))
}

fn add(args: &[String]) -> anyhow::Result<()> {
    use std::io::Read;
    let usage = || {
        anyhow::anyhow!(
            "usage: keyshift add <claude|codex> <NAME> [--base-url URL] [--bearer] < keyfile"
        )
    };
    let tool = parse_tool(args.first().ok_or_else(usage)?)?;
    let name = args.get(1).ok_or_else(usage)?.trim().to_owned();
    let (mut base_url, mut bearer) = (None, false);
    let mut rest = args[2..].iter();
    while let Some(a) = rest.next() {
        match a.as_str() {
            "--base-url" => {
                base_url = Some(
                    rest.next()
                        .ok_or_else(usage)?
                        .trim_end_matches('/')
                        .to_owned(),
                )
            }
            "--bearer" => bearer = true,
            _ => return Err(usage()),
        }
    }
    let store = Store::load()?;
    if store.find(tool, &name).is_some() {
        anyhow::bail!("a {} key named “{name}” already exists", tool.name());
    }
    let mut key = String::new();
    std::io::stdin().read_to_string(&mut key)?;
    let profile = crate::model::Profile {
        id: crate::model::new_id(),
        tool,
        name,
        base_url,
        bearer: bearer && tool == Tool::Claude,
        fingerprint: String::new(),
        last4: String::new(),
        credit: None,
    };
    let p = futures_lite::future::block_on(switcher::save_profile(profile, Some(key.trim())))?;
    println!(
        "Saved {} key “{}” ({}) as {}",
        tool.name(),
        p.name,
        p.masked(),
        p.id
    );
    Ok(())
}

fn remove(tool: &str, key: &str) -> anyhow::Result<()> {
    let tool = parse_tool(tool)?;
    let store = Store::load()?;
    let p = store
        .find(tool, key)
        .ok_or_else(|| anyhow::anyhow!("no {} key named “{key}”", tool.name()))?;
    let name = p.name.clone();
    futures_lite::future::block_on(switcher::delete_profile(&p.id.clone()))?;
    println!("Removed “{name}”");
    Ok(())
}

fn use_cmd(tool: &str, target: &str) -> anyhow::Result<()> {
    let tool = parse_tool(tool)?;
    let store = Store::load()?;
    let target = Target::parse(&store, tool, target)?;
    let msg = futures_lite::future::block_on(switcher::activate(tool, &target, &store))?;
    println!("{msg}");
    Ok(())
}

fn usage_cmd() -> anyhow::Result<()> {
    use crate::timeutil::{human_duration, now};
    let store = Store::load()?;
    futures_lite::future::block_on(async {
        for tool in Tool::ALL {
            crate::auto::refresh_usage(tool, true).await;
        }
        crate::auto::refresh_credit(&store, true).await;
        crate::money::refresh_fx(&store, false).await;
    });
    let state = crate::state::State::load();
    let t = now();
    for tool in Tool::ALL {
        println!("{}:", tool.name());
        match state.usage.get(&tool) {
            Some(u) => {
                for (label, w) in [("session", &u.session), ("weekly", &u.weekly)] {
                    if let Some(w) = w {
                        let reset = w
                            .resets_at
                            .map(|r| format!(", resets in {}", human_duration(r - t)))
                            .unwrap_or_default();
                        println!("  {label:<8} {:>5.1}%{reset}", w.effective(t));
                    }
                }
                if let Some(h) = u.active_hit(t) {
                    println!(
                        "  limit reached ({}), resets in {}",
                        h.kind,
                        human_duration(h.resets_at - t)
                    );
                }
                println!(
                    "  (measured {} ago, {})",
                    human_duration(t - u.measured_at),
                    u.source
                );
            }
            None => println!("  no usage data"),
        }
        for p in store.for_tool(tool) {
            if let (Some(c), Some(cs)) = (p.credit, state.credit.get(&p.id)) {
                match &cs.error {
                    Some(e) => println!("  “{}”: credit unknown ({e})", p.name),
                    None => println!(
                        "  “{}”: {} left of {}",
                        p.name,
                        crate::money::show_with(c.balance_cents - cs.spent_cents, &store, &state),
                        crate::money::show_with(c.balance_cents, &store, &state)
                    ),
                }
            }
        }
    }
    Ok(())
}

fn currency_cmd(arg: Option<&str>) -> anyhow::Result<()> {
    use crate::money::Currency;
    let mut store = Store::load()?;
    let Some(arg) = arg else {
        println!("{}", if store.currency == Currency::Eur { "eur" } else { "usd" });
        return Ok(());
    };
    store.currency = match arg.to_ascii_lowercase().as_str() {
        "usd" | "dollar" | "dollars" | "$" => Currency::Usd,
        "eur" | "euro" | "euros" | "€" => Currency::Eur,
        other => anyhow::bail!("unknown currency “{other}” (usd or eur)"),
    };
    store.save()?;
    futures_lite::future::block_on(crate::money::refresh_fx(&store, true));
    if let (Currency::Eur, Some(fx)) = (store.currency, crate::state::State::load().fx) {
        println!("Showing euros (1 USD = {:.4} EUR, ECB {})", fx.usd_to_eur, fx.date);
    } else if store.currency == Currency::Eur {
        println!("Showing euros once an exchange rate can be fetched");
    } else {
        println!("Showing dollars");
    }
    Ok(())
}

fn credit_cmd(args: &[String]) -> anyhow::Result<()> {
    use std::io::{IsTerminal, Read};
    let [tool, key, balance] = args else {
        anyhow::bail!("usage: keyshift credit <claude|codex> <KEY> <BALANCE|off> [< admin-key-file]");
    };
    let tool = parse_tool(tool)?;
    let store = Store::load()?;
    let p = store
        .find(tool, key)
        .ok_or_else(|| anyhow::anyhow!("no {} key named “{key}”", tool.name()))?
        .clone();
    if balance.eq_ignore_ascii_case("off") {
        futures_lite::future::block_on(switcher::stop_credit(&p.id))?;
        println!("Stopped tracking credit for “{}”", p.name);
        return Ok(());
    }
    let cents = crate::billing::parse_dollars(balance)
        .ok_or_else(|| anyhow::anyhow!("“{balance}” isn't an amount in dollars"))?;
    let mut admin = String::new();
    if !std::io::stdin().is_terminal() {
        std::io::stdin().read_to_string(&mut admin)?;
    }
    let admin = (!admin.trim().is_empty()).then(|| admin.trim().to_owned());
    futures_lite::future::block_on(switcher::set_credit(&p.id, admin, Some(cents)))?;
    let state = crate::state::State::load();
    let store = Store::load()?;
    let p = store.get(&p.id).cloned().unwrap_or(p);
    match (switcher::credit_left(&p, &state), state.credit.get(&p.id)) {
        (_, Some(cs)) if cs.error.is_some() => println!("Tracking, but the first check failed: {}", cs.error.as_deref().unwrap_or("")),
        (Some(left), _) => println!("Tracking “{}”: {} left", p.name, crate::money::show_with(left, &store, &state)),
        _ => println!("Tracking “{}”", p.name),
    }
    Ok(())
}
