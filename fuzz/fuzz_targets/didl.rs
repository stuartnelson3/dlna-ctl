//! A list of tracks from the media server.

#![no_main]

use dlna_ctl_upnp::didl::Object;
use dlna_ctl_upnp::fuzz_support::{SENDER, parse_didl};
use dlna_ctl_upnp::metadata;
use dlna_ctl_upnp::text::DisplayText;
use libfuzzer_sys::fuzz_target;

fn check(text: &DisplayText) {
    assert!(!text.as_str().chars().any(char::is_control));
}

fuzz_target!(|text: &str| {
    for object in parse_didl(text).unwrap_or_default() {
        match object {
            Object::Container(container) => check(&container.title),
            Object::Item(item) => {
                check(&item.title);
                item.artist.iter().chain(&item.album).for_each(check);
                if let Ok(resource) = &item.resource {
                    assert_eq!(resource.url.host(), SENDER);
                    // What goes to the amp must be a valid list with one item.
                    let document = metadata::write(&item, resource);
                    assert_eq!(parse_didl(&document).map(|list| list.len()), Ok(1));
                }
            }
        }
    }
});
