use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
};

use allenheath_sq::{
    DEFAULT_PORT, FirmwareGeneration,
    midi::{MidiChannel, MidiCodec, MidiMessage},
    simulator::{NativeSimulator, SimulatorControls, WriteFault},
};
use clap::Parser;
use native_io::Codec;

#[derive(Parser)]
#[command(about = "Run an Allen & Heath SQ Native Simulator")]
struct Args {
    #[arg(long, default_value_t = SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_PORT)))]
    bind: SocketAddr,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=16))]
    midi_channel: u8,
    /// Firmware to simulate (1.5, 1.6, or 2 for SQ+)
    #[arg(long, default_value = "1.5")]
    firmware: FirmwareGeneration,
    /// Accept front-panel commands on stdin and acknowledge them on stdout
    #[arg(long)]
    stdin_control: bool,
    /// Apply a front-panel command before accepting clients. Repeat for multiple commands.
    #[arg(long)]
    initialize: Vec<String>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let args = Args::parse();
    let simulator = NativeSimulator::bind(
        args.bind,
        args.firmware,
        MidiChannel::new(args.midi_channel).unwrap(),
    )
    .await?;
    let controls = simulator.controls();
    for command in args.initialize {
        control(&controls, &command)?;
    }
    println!("Native Simulator listening on {}", simulator.local_addr()?);
    if args.stdin_control {
        std::thread::spawn(move || {
            for line in io::stdin().lines() {
                let Ok(line) = line else { break };
                match control(&controls, &line) {
                    Ok(response) => println!("{response}"),
                    Err(error) => println!("Error: {error}"),
                }
            }
        });
    }
    simulator.run().await
}

fn control(controls: &SimulatorControls, line: &str) -> io::Result<String> {
    let fields = line.split_ascii_whitespace().collect::<Vec<_>>();
    match fields.as_slice() {
        ["mute", input, value @ ("0" | "1")] => controls.set_mute(number(input)?, *value == "1")?,
        ["fader", input, raw] => controls.set_fader_raw(number(input)?, number(raw)?)?,
        ["set", target @ .., raw] if !target.is_empty() => {
            controls.set(&target.join(" "), number(raw)?)?;
        }
        ["get", target @ ..] if !target.is_empty() => {
            return Ok(format!("OK raw={}", controls.raw(&target.join(" "))?));
        }
        ["counts"] => {
            return Ok(format!(
                "OK get={} set={}",
                controls.get_count(),
                controls.set_count()
            ));
        }
        ["connections"] => return Ok(format!("OK connections={}", controls.connection_count())),
        ["peak-connections"] => {
            return Ok(format!(
                "OK connections={}",
                controls.peak_connection_count()
            ));
        }
        ["silent", mode @ ("on" | "off")] => controls.set_silent(*mode == "on"),
        ["disconnect"] => controls.disconnect_clients(&[]),
        ["split-reconnect", before, after] => {
            let before = hex(before)?;
            controls.send_on_next_connection(hex(after)?);
            controls.disconnect_clients(&before);
        }
        ["drop-write"] => controls.fault_next_write(WriteFault::Drop),
        ["drop-read-back"] => controls.fault_next_write(WriteFault::DropReadBack),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected set ROLE_PATH|HEX_ADDRESS RAW, get ROLE_PATH|HEX_ADDRESS, mute INPUT 0|1, fader INPUT RAW, counts, connections, peak-connections, silent on|off, disconnect, split-reconnect OLD_HEX NEW_HEX, drop-write or drop-read-back",
            ));
        }
    }
    Ok(String::from("OK"))
}

fn hex(bytes: &str) -> io::Result<Vec<u8>> {
    let command = MidiCodec::new(MidiChannel::default()).parse_native_command(bytes)?;
    let MidiMessage::Raw(bytes) = command else {
        unreachable!("hex commands contain raw MIDI bytes")
    };
    Ok(bytes)
}

fn number<T: std::str::FromStr>(input: &str) -> io::Result<T> {
    input.parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid number: {input}"),
        )
    })
}
