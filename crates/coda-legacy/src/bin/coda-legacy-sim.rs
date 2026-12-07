use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4},
};

use clap::Parser;
use coda_legacy::{
    DISCOVERY_PORT,
    simulator::{NativeSimulator, SimulatorControls, WriteFault},
};
use tokio::sync::oneshot;

#[derive(Parser)]
#[command(about = "Run a CODA Legacy Native Simulator")]
struct Args {
    #[arg(long, default_value_t = SocketAddrV4::new(Ipv4Addr::LOCALHOST, DISCOVERY_PORT))]
    bind: SocketAddrV4,
    #[arg(long)]
    model: String,
    #[arg(long)]
    mac: String,
    /// Answer discovery and stay silent for other Native commands
    #[arg(long)]
    scan_only: bool,
    /// Accept front-panel commands on stdin and acknowledge them on stdout
    #[arg(long)]
    stdin_control: bool,
    /// Log incoming and outgoing UDP datagrams with timestamps on stderr
    #[arg(long)]
    log_packets: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let args = Args::parse();
    let simulator = NativeSimulator::bind(args.bind, args.model, &args.mac)
        .await?
        .with_scan_only(args.scan_only);
    println!("Native Simulator listening on {}", simulator.local_addr()?);
    if args.log_packets {
        let mut packets = simulator.controls().subscribe_packets();
        let started_at = std::time::Instant::now();
        tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;

            loop {
                match packets.recv().await {
                    Ok(packet) => eprintln!(
                        "{:?} {:?} {} {:?}",
                        packet.at.duration_since(started_at),
                        packet.direction,
                        packet.peer,
                        packet.payload,
                    ),
                    Err(RecvError::Lagged(count)) => {
                        eprintln!("Packet log skipped {count} entries")
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }
    if args.stdin_control {
        let controls = simulator.controls();
        std::thread::spawn(move || {
            let mut held_reply = None;
            for line in io::stdin().lines() {
                let Ok(line) = line else { break };
                if line == "counts" {
                    let mut response = String::from("OK");
                    for (command, count) in controls.request_counts() {
                        use std::fmt::Write as _;
                        write!(response, " {command}={count}").unwrap();
                    }
                    println!("{response}");
                    continue;
                }
                match apply_control(&controls, &mut held_reply, &line) {
                    Ok(()) => println!("OK"),
                    Err(error) => println!("Error: {error}"),
                }
            }
        });
    }
    simulator.run().await
}

fn apply_control(
    controls: &SimulatorControls,
    held_reply: &mut Option<oneshot::Sender<()>>,
    line: &str,
) -> io::Result<()> {
    match line {
        "drop-write" => {
            controls.fault_next_write(WriteFault::Drop);
            return Ok(());
        }
        "alter-write" => {
            controls.fault_next_write(WriteFault::Alter);
            return Ok(());
        }
        "hold" if held_reply.is_none() => {
            *held_reply = Some(controls.hold_next_read());
            return Ok(());
        }
        "hold" => return Err(io::Error::other("a reply is already held")),
        "release" => {
            return held_reply
                .take()
                .ok_or_else(|| io::Error::other("no reply is held"))?
                .send(())
                .map_err(|()| io::Error::other("the held reply is gone"));
        }
        _ => {}
    }
    if let Some(reply) = line.strip_prefix("stray ")
        && !reply.is_empty()
    {
        controls.inject_before_next_read(reply);
        return Ok(());
    }
    let fields = line.split_ascii_whitespace().collect::<Vec<_>>();
    if let [command, channel, value] = fields.as_slice()
        && let Ok(channel) = channel.parse()
    {
        match *command {
            "gain" => {
                if let Ok(tenths_db) = value.parse() {
                    return controls.set_gain(channel, tenths_db);
                }
            }
            "mute" if matches!(*value, "0" | "1") => {
                return controls.set_mute(channel, *value == "1");
            }
            _ => {}
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "expected gain CHANNEL TENTHS_DB, mute CHANNEL 0|1, stray REPLY, hold, release, drop-write, alter-write, or counts",
    ))
}
