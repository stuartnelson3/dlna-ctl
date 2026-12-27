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
    println!("Searching for devices...");
    let devices = search(finder)?;
    let choose = |known: Option<HttpUrl>, kind: Kind| match known {
        Some(location) => Ok(location),
        None => choose(&devices, kind, &mut io::stdin().lock(), &mut io::stdout()),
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

fn describe(device: &Device) -> String {
    let host = device.location.host();
    format!("{} ({}), {host}", device.name, device.model)
}

/// Takes the only device of this kind and says so, or asks.
fn choose(
    devices: &[Device],
    kind: Kind,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> Result<HttpUrl, String> {
    let failed = |error: io::Error| error.to_string();
    let name = kind.name;
    let devices: Vec<&Device> = devices.iter().filter(|d| (kind.matches)(d)).collect();
    match devices.as_slice() {
        [] => {
            return Err(format!(
                "No {name} answered. If there is one, give its location or the network \
                 interface in the config file."
            ));
        }
        [device] => {
            writeln!(output, "Found one {name}: {}", describe(device)).map_err(failed)?;
            return Ok(device.location.clone());
        }
        _ => {}
    }
    writeln!(output, "\nWhich {name}?").map_err(failed)?;
    for (number, device) in (1..).zip(&devices) {
        writeln!(output, "  {number}  {}", describe(device)).map_err(failed)?;
    }
    loop {
        write!(output, "Number: ").map_err(failed)?;
        output.flush().map_err(failed)?;
        let mut line = String::new();
        if input.read_line(&mut line).map_err(failed)? == 0 {
            return Err(format!("No {name} was chosen."));
        }
        let number: Option<usize> = line.trim().parse().ok();
        let device = number.and_then(|number| devices.get(number.checked_sub(1)?));
        if let Some(device) = device {
            return Ok(device.location.clone());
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

    fn answer(devices: &[Device], input: &str) -> (Result<String, String>, String) {
        let mut output = Vec::new();
        let result = choose(devices, RENDERER, &mut input.as_bytes(), &mut output);
        let result = result.map(|location| location.host().to_string());
        (result, String::from_utf8(output).unwrap())
    }

    #[test]
    fn the_only_device_needs_no_question() {
        let (result, output) = answer(&[device(1, true), device(2, false)], "");
        assert_eq!(result, Ok("10.0.0.2".to_string()));
        assert_eq!(output, "Found one amplifier: Device 2 (Model), 10.0.0.2\n");
    }

    #[test]
    fn the_user_chooses_by_number() {
        let devices = [device(1, false), device(2, true), device(3, false)];
        let (result, output) = answer(&devices, "x\n0\n3\n 2 \n");
        assert_eq!(result, Ok("10.0.0.3".to_string()));
        assert!(output.contains("  2  Device 3 (Model), 10.0.0.3\n"));
        assert_eq!(output.matches("Number: ").count(), 4);
        assert!(answer(&devices, "").0.is_err());
    }

    #[test]
    fn no_device_is_an_error() {
        assert!(answer(&[device(1, true)], "1\n").0.is_err());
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
