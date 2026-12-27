// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use latchat::{CallStatus, ConnectionStatus, Latchat, Listener, Media};
use tokio::io::{AsyncBufReadExt, BufReader, stdin};

const HELP: &str = "invite | join <invite> | list | read <id> | send <id> <text>
    | search <text>
    | group <name> <id>... | members <id> | timer <id> <seconds>
    | mute <id> | unmute <id>
    | device | link <invite> | devices | confirm <id> | remove-device <id>
    | reply <message> <text> | edit <message> <text>
    | forward <message> <id>
    | delete <message> | react <message> <emoji>
    | poll <id> <question>,<option>,<option>...
    | vote <message> <option> | number <id>
    | servers | host | use-server <onion> | drop-server <onion>
    | send-file <id> <path> | save <id> <directory> | call <id>
    | answer | hang-up | bridge <line> | quit";

struct Printer;

impl Listener for Printer {
    fn connection_changed(&self, status: ConnectionStatus) {
        println!("* {status:?}");
    }

    fn data_changed(&self) {}

    fn message_received(&self, conversation: i64, sender: String, text: String) {
        println!("[{conversation}] {sender}: {text}");
    }

    fn message_deleted(&self, conversation: i64) {
        println!("[{conversation}] a message was deleted");
    }

    fn call_changed(&self, status: CallStatus) {
        println!("* call with {}: {:?}", status.name, status.state);
    }

    fn media_received(&self, _: Media) {}
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [directory, name, lyrebird] = arguments.as_slice() else {
        return Err("usage: chat <directory> <name> <path of lyrebird>".into());
    };

    let example_key = vec![0; 32];
    let app = Latchat::open(
        directory.clone(),
        lyrebird.clone(),
        example_key,
        Arc::new(Printer),
    )?;
    app.set_name(name.clone())?;
    if !app.has_bridges()? {
        set_up_bridges(&app).await?;
    }
    app.connect().await?;
    println!("{HELP}");

    let mut lines = BufReader::new(stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line == "quit" {
            break;
        }
        if let Err(error) = run(&app, &line).await {
            println!("! {error}");
        }
    }
    Ok(())
}

async fn set_up_bridges(app: &Latchat) -> Result<(), Box<dyn std::error::Error>> {
    let Some(captcha) = app.request_bridges().await? else {
        return Ok(());
    };
    std::fs::write("captcha.jpg", captcha.image)?;
    print!("Text in captcha.jpg: ");
    io::stdout().flush()?;
    let mut solution = String::new();
    io::stdin().read_line(&mut solution)?;
    app.solve_captcha(captcha.challenge, solution.trim().into())
        .await?;
    Ok(())
}

async fn run(app: &Latchat, line: &str) -> Result<(), Box<dyn std::error::Error>> {
    let words: Vec<&str> = line.splitn(3, ' ').collect();
    match words.as_slice() {
        ["invite"] => println!("{}", app.create_invite()?),
        ["join", invite] => {
            println!("joining as [{}]", app.accept_invite((*invite).into())?)
        }
        ["list"] => {
            for conversation in app.conversations()? {
                let state = conversation.state;
                println!("[{}] {} {state:?}", conversation.id, conversation.name);
            }
        }
        ["read", id] => {
            for message in app.messages(id.parse()?, 100)? {
                let sender = message.sender.unwrap_or("me".into());
                let (id, text, state) = (message.id, message.text, message.state);
                println!("#{id} {sender}: {text} ({state:?})");
                for reaction in message.reactions {
                    println!("    {reaction:?}");
                }
                for option in message.poll.into_iter().flat_map(|poll| poll.options) {
                    println!("    {option:?}");
                }
            }
            app.mark_read(id.parse()?)?;
        }
        ["search", ..] => {
            for found in app.search(words[1..].join(" "))? {
                println!("[{}] #{} {}", found.conversation, found.id, found.text);
            }
        }
        ["send", id, text] => app.send_text(id.parse()?, (*text).into())?,
        ["reply", message, text] => app.reply(message.parse()?, (*text).into())?,
        ["edit", message, text] => app.edit(message.parse()?, (*text).into())?,
        ["forward", message, id] => app.forward(message.parse()?, id.parse()?)?,
        ["delete", message] => app.delete_message(message.parse()?)?,
        ["react", message, emoji] => {
            app.react(message.parse()?, Some((*emoji).into()))?
        }
        ["poll", id, words] => {
            let mut words = words.split(',').map(str::to_owned);
            let question = words.next().unwrap_or_default();
            app.send_poll(id.parse()?, question, words.collect(), false)?;
        }
        ["vote", message, option] => app.vote(message.parse()?, vec![option.parse()?])?,
        ["number", id] => println!("{}", app.safety_number(id.parse()?)?),
        ["group", name, ids] => {
            let ids: Result<Vec<i64>, _> = ids.split(' ').map(str::parse).collect();
            println!("[{}] {name}", app.create_group((*name).into(), ids?)?);
        }
        ["members", id] => println!("{:?}", app.group_members(id.parse()?)?),
        ["timer", id, seconds] => app.set_timer(id.parse()?, seconds.parse()?)?,
        ["mute", id] => app.set_muted(id.parse()?, true)?,
        ["unmute", id] => app.set_muted(id.parse()?, false)?,
        ["device"] => println!("{}", app.create_device_invite()?),
        ["link", invite] => app.link_to((*invite).into(), "Desktop".into())?,
        ["devices"] => println!("{:?}", app.devices()?),
        ["confirm", id] => app.confirm_device(id.parse()?)?,
        ["remove-device", id] => app.remove_device(id.parse()?)?,
        ["servers"] => println!("{:?}", app.mailboxes()?),
        ["host"] => println!("{}", app.add_hidden_service()?),
        ["use-server", onion] => app.add_server((*onion).into())?,
        ["drop-server", onion] => app.remove_mailbox((*onion).into())?,
        ["send-file", id, path] => {
            let path = Path::new(path);
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let mime = "application/octet-stream".into();
            app.send_file(id.parse()?, name.into(), mime, std::fs::read(path)?)?;
        }
        ["save", id, directory] => {
            for message in app.messages(id.parse()?, 100)? {
                let Some(mime) = message.mime else { continue };
                let name = message.text.replace('/', "_");
                let path = Path::new(directory).join(format!("{}-{name}", message.id));
                let file = app.file(message.id)?;
                println!("{} {mime} {} bytes", path.display(), file.len());
                std::fs::write(path, file)?;
            }
        }
        ["call", id] => app.start_call(id.parse()?, false).await?,
        ["answer"] => app.accept_call().await?,
        ["hang-up"] => app.end_call(),
        ["bridge", ..] => {
            let bridge = line.trim_start_matches("bridge ");
            app.use_bridges(bridge.into()).await?;
        }
        _ => println!("{HELP}"),
    }
    Ok(())
}
