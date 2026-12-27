//! Finds devices, and asks the user which ones to use. This runs before the
//! terminal changes to the full screen.

use std::io::{self, BufRead, Write};

use dlna_ctl_core::devices::{Device, Finder, discover};
use dlna_ctl_core::protocol::HttpUrl;

/// Prints all devices, with the lines for the config file.
pub fn print_devices(finder: &Finder, output: &mut impl Write) -> Result<(), String> {
    let devices = search(finder)?;
    write_devices(&devices, output).map_err(|error| error.to_string())
}

/// The server and the renderer to use. Searches only if one is not known.
pub fn devices(
    server: Option<HttpUrl>,
    renderer: Option<HttpUrl>,
    finder: &Finder,
) -> Result<(HttpUrl, HttpUrl), String> {
    if let (Some(server), Some(renderer)) = (&server, &renderer) {
        return Ok((server.clone(), renderer.clone()));
    }
    let look = || {
        println!("Searching for devices...");
        search(finder)
    };
    let mut devices = look()?;
    let mut choose = |known: Option<HttpUrl>, kind: Kind| -> Result<HttpUrl, String> {
        if let Some(location) = known {
            return Ok(location);
        }
        loop {
            let answer = ask(&devices, kind, &mut io::stdin().lock(), &mut io::stdout())?;
            match answer {
                Answer::Device(location) => return Ok(location),
                Answer::SearchAgain => devices = look()?,
            }
        }
    };
    Ok((choose(server, SERVER)?, choose(renderer, RENDERER)?))
}

fn search(finder: &Finder) -> Result<Vec<Device>, String> {
    discover(finder).map_err(|error| format!("The search failed: {error}."))
}

#[derive(Clone, Copy)]
struct Kind {
    name: &'static str,
    /// The section in the config file.
    section: &'static str,
    matches: fn(&Device) -> bool,
}

const SERVER: Kind = Kind {
    name: "media server",
    section: "server",
    matches: |device| device.is_server,
};

const RENDERER: Kind = Kind {
    name: "amplifier",
    section: "renderer",
    matches: |device| device.is_renderer,
};

fn write_devices(devices: &[Device], output: &mut impl Write) -> io::Result<()> {
    if devices.is_empty() {
        return writeln!(output, "No device answered.");
    }
    for kind in [SERVER, RENDERER] {
        for device in devices.iter().filter(|device| (kind.matches)(device)) {
            writeln!(output, "# {} ({})", device.name, device.model)?;
            writeln!(output, "[{}]", kind.section)?;
            writeln!(output, "location = \"{}\"\n", device.location.as_str())?;
        }
    }
    Ok(())
}

enum Answer {
    Device(HttpUrl),
    SearchAgain,
}

/// Asks also if there is only one device. The right one can be off.
fn ask(
    devices: &[Device],
    kind: Kind,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> Result<Answer, String> {
    let failed = |error: io::Error| error.to_string();
    let name = kind.name;
    let devices: Vec<&Device> = devices.iter().filter(|d| (kind.matches)(d)).collect();
    if devices.is_empty() {
        writeln!(
            output,
            "\nNo {name} answered. Is it on? The config file can also give its location, \
             or the network interface."
        )
        .map_err(failed)?;
    } else {
        writeln!(output, "\nWhich {name}?").map_err(failed)?;
    }
    for (number, device) in (1..).zip(&devices) {
        let (title, model, host) = (&device.name, &device.model, device.location.host());
        writeln!(output, "  {number}  {title} ({model}), {host}").map_err(failed)?;
    }
    writeln!(output, "  r  Search again").map_err(failed)?;
    loop {
        write!(output, "> ").map_err(failed)?;
        output.flush().map_err(failed)?;
        let mut line = String::new();
        if input.read_line(&mut line).map_err(failed)? == 0 {
            return Err(format!("No {name} was chosen."));
        }
        let line = line.trim();
        if line == "r" {
            return Ok(Answer::SearchAgain);
        }
        let number: Option<usize> = line.parse().ok();
        let device = number.and_then(|number| devices.get(number.checked_sub(1)?));
        if let Some(device) = device {
            return Ok(Answer::Device(device.location.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dlna_ctl_core::protocol::{AddressPolicy, DisplayText};

    fn device(number: u8, is_server: bool) -> Device {
        let url = format!("http://10.0.0.{number}/description.xml");
        Device {
            location: HttpUrl::parse(&url, AddressPolicy::PrivateLan).unwrap(),
            name: DisplayText::new(&format!("Device {number}")),
            model: DisplayText::new("Model"),
            is_server,
            is_renderer: !is_server,
        }
    }

    /// The host of the chosen device, or `again`, and the output.
    fn answer(devices: &[Device], input: &str) -> (Result<String, String>, String) {
        let mut output = Vec::new();
        let result = ask(devices, RENDERER, &mut input.as_bytes(), &mut output);
        let result = result.map(|answer| match answer {
            Answer::Device(location) => location.host().to_string(),
            Answer::SearchAgain => "again".to_string(),
        });
        (result, String::from_utf8(output).unwrap())
    }

    #[test]
    fn the_user_also_chooses_the_only_device() {
        let devices = [device(1, true), device(2, false)];
        assert_eq!(answer(&devices, "1\n").0, Ok("10.0.0.2".to_string()));
        assert_eq!(answer(&devices, "r\n").0, Ok("again".to_string()));
        assert!(answer(&devices, "\n").0.is_err());
    }

    #[test]
    fn the_user_chooses_by_number() {
        let devices = [device(1, false), device(2, true), device(3, false)];
        let (result, output) = answer(&devices, "x\n0\n3\n 2 \n");
        assert_eq!(result, Ok("10.0.0.3".to_string()));
        assert!(output.contains("  2  Device 3 (Model), 10.0.0.3\n"));
        assert_eq!(output.matches("> ").count(), 4);
        assert!(answer(&devices, "").0.is_err());
    }

    #[test]
    fn a_missing_device_can_come_later() {
        let (result, output) = answer(&[device(1, true)], "1\nr\n");
        assert_eq!(result, Ok("again".to_string()));
        assert!(output.contains("No amplifier answered."));
    }

    #[test]
    fn the_list_can_go_into_the_config_file() {
        let mut output = Vec::new();
        write_devices(&[device(1, true), device(2, false)], &mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.starts_with("# Device 1 (Model)\n[server]\nlocation = "));
        let config: dlna_ctl_core::config::Config = toml::from_str(&text).unwrap();
        assert!(config.renderer.location.unwrap().contains("10.0.0.2"));
    }
}
