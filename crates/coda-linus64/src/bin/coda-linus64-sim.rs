use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
};

use clap::Parser;
use coda_linus64::{
    DEFAULT_PORT,
    simulator::{NativeSimulator, SimulatorControls},
};
use gateway_core::MacAddress;

#[derive(Parser)]
#[command(about = "Run a CODA LINUS6.4 Native Simulator")]
struct Args {
    #[arg(long, default_value_t = SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_PORT)))]
    bind: SocketAddr,
    #[arg(long)]
    mac: MacAddress,
    /// Accept front-panel commands on stdin and acknowledge them on stdout
    #[arg(long)]
    stdin_control: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let args = Args::parse();
    let simulator = NativeSimulator::bind(args.bind, args.mac).await?;
    println!("Native Simulator listening on {}", simulator.local_addr()?);
    if args.stdin_control {
        let controls = simulator.controls();
        std::thread::spawn(move || {
            for line in io::stdin().lines() {
                let Ok(line) = line else { break };
                match apply_control(&controls, &line) {
                    Ok(()) => println!("OK"),
                    Err(error) => println!("Error: {error}"),
                }
            }
        });
    }
    simulator.run().await
}

fn apply_control(controls: &SimulatorControls, line: &str) -> io::Result<()> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected gain CHANNEL DB, mute CHANNEL true|false, readback JSON, or drop-write",
        )
    };
    if let Some(sample) = line.strip_prefix("readback ") {
        let sample = serde_json::from_str(sample)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        return controls.set_readback_sample(sample);
    }
    let fields = line.split_ascii_whitespace().collect::<Vec<_>>();
    if let ["drop-write"] = fields.as_slice() {
        controls.drop_next_write();
        return Ok(());
    }
    if let [command, channel, value] = fields.as_slice()
        && let Ok(channel) = channel.parse()
    {
        match *command {
            "gain" => return controls.set_gain(channel, value.parse().map_err(|_| invalid())?),
            "mute" => return controls.set_mute(channel, value.parse().map_err(|_| invalid())?),
            _ => {}
        }
    }
    Err(invalid())
}
