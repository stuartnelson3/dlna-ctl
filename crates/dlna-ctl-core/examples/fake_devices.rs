//! A media server and an amplifier that exist only on this computer. Use them
//! to try the program without real devices. The amplifier makes no sound.
//!
//! The whole-player tests use the same fakes, from `tests/support/`.

#[allow(dead_code, reason = "the tests use more of it")]
#[path = "../tests/support/mod.rs"]
mod support;

use std::io;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::process::ExitCode;

use support::flac::{file, file_at, loud, other};
use support::{Album, Fakes, File, Mode};

const USAGE: &str = "\
usage: fake_devices [ADDRESS]

Prints a config file for dlna-ctl, and runs until Ctrl-C. ADDRESS is a private
address of this computer. dlna-ctl does not use 127.0.0.1, so other devices in
your network can reach the fakes too.";

const CD: &str = "sampleFrequency=\"44100\" bitsPerSample=\"16\" bitrate=\"88200\"";
const STUDIO: &str = "sampleFrequency=\"96000\" bitsPerSample=\"24\" bitrate=\"345000\"";

fn main() -> ExitCode {
    let address = match std::env::args().nth(1) {
        Some(text) => text.parse().ok(),
        None => own_address().ok(),
    };
    let Some(address) = address.filter(Ipv4Addr::is_private) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let fakes = Fakes::start_at(address, library(), Mode::LikeSa2);
    println!("[server]\nlocation = \"{}\"", fakes.server.as_str());
    println!("[renderer]\nlocation = \"{}\"", fakes.renderer.as_str());
    loop {
        std::thread::park();
    }
}

/// The address that this computer has in its network.
fn own_address() -> io::Result<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    // This chooses a route, and sends nothing. The address is for examples.
    socket.connect(("192.0.2.1", 9))?;
    match socket.local_addr()?.ip() {
        IpAddr::V4(address) => Ok(address),
        IpAddr::V6(_) => Err(io::ErrorKind::Unsupported.into()),
    }
}

/// Nobody made this music.
fn library() -> Vec<Album> {
    let album = |id, title, artist, format, files| Album {
        id,
        title,
        artist,
        format,
        files,
    };
    let mut albums = vec![
        album(
            "1",
            "Harbour at Low Tide",
            "The Paper Boats",
            CD,
            vec![
                loud("Slack Water", 1, 1900),
                loud("Rope and Tar", 2, 2300),
                file("The Ferry Is Late", 3, 2700),
                file("Lanterns", 4, 130),
                file("Out Past the Wall", 5, 3400),
            ],
        ),
        album(
            "2",
            "Night Bus",
            "Ida Vester",
            STUDIO,
            vec![
                file_at("Top Deck", 6, 4000, 96_000),
                file_at("Rain on Line 9", 7, 5200, 96_000),
            ],
        ),
        album(
            "3",
            "Kitchen Tapes",
            "Uncle Radish",
            "sampleFrequency=\"44100\" bitrate=\"24000\"",
            vec![other("Kettle Song"), other("Two Spoons")],
        ),
    ];
    let more = [
        ("4", "Letters to a Lighthouse"),
        ("5", "Moss Garden"),
        ("6", "Paper Moon Motel"),
        ("7", "Seven Small Machines"),
        ("8", "Songs for an Empty Pool"),
        ("9", "The Long Way to Work"),
    ];
    let empty = more.map(|(id, title)| album(id, title, "Various", CD, Vec::<File>::new()));
    albums.extend(empty);
    albums.push(album(
        "10",
        "Winter Bicycle",
        "Various",
        CD,
        vec![
            // Every client must show this as text.
            file("<img src=x onerror=alert(1)>", 8, 2300),
            file(
                "A Title That Is Much Too Long for the Screen of a Small Phone, and Goes On",
                9,
                2300,
            ),
        ],
    ));
    albums
}
