use std::io::{self, Write};
use std::sync::Arc;

use latchat::{CallStatus, ConnectionStatus, Latchat, Listener, Media};
use tokio::io::{AsyncBufReadExt, BufReader, stdin};

const HELP: &str = "invite | join <invite> | list | read <id> | send <id> <text>
    | call <id> | answer | hang-up | bridge <line> | quit";

struct Printer;

impl Listener for Printer {
    fn connection_changed(&self, status: ConnectionStatus) {
        println!("* {status:?}");
    }

    fn data_changed(&self) {}

    fn message_received(&self, conversation: i64, sender: String, text: String) {
        println!("[{conversation}] {sender}: {text}");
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
            for message in app.messages(id.parse()?)? {
                let sender = message.sender.unwrap_or("me".into());
                println!("{sender}: {} ({:?})", message.text, message.state);
            }
        }
        ["send", id, text] => app.send_text(id.parse()?, (*text).into())?,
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
