//! A line from a player to a client, which can be on another computer.

#![no_main]

use dlna_ctl_protocol::{Answer, Entry, Object, State, Text, ToClient, decode, encode, read_hello};
use libfuzzer_sys::fuzz_target;

fn check(text: &Text) {
    assert!(!text.as_str().chars().any(char::is_control));
}

fn check_entry(entry: &Entry) {
    check(&entry.title);
    entry.artist.iter().chain(&entry.album).for_each(check);
}

fn check_state(state: &State) {
    state.error.iter().for_each(check);
    let current = state.current.iter().map(|current| &current.entry);
    let coming = state.coming.iter().map(|coming| &coming.entry);
    current.chain(coming).for_each(check_entry);
}

fn check_object(object: &Object) {
    match object {
        Object::Container { title, artist, .. } => {
            check(title);
            artist.iter().for_each(check);
        }
        Object::Track {
            title,
            artist,
            album,
            ..
        } => {
            check(title);
            artist.iter().chain(album).for_each(check);
        }
    }
}

fuzz_target!(|line: &[u8]| {
    let _ = read_hello::<ToClient>(line);
    let Ok(message) = decode::<ToClient>(line) else {
        return;
    };
    match &message {
        ToClient::Hello(hello) => check(&hello.version),
        ToClient::Refused(text) => check(text),
        ToClient::Queue(queue) => queue.entries.iter().for_each(check_entry),
        ToClient::State(state) => check_state(state),
        ToClient::Reply(reply) => match &reply.answer {
            Answer::State(state) => check_state(state),
            Answer::Page(page) => page.objects.iter().for_each(check_object),
            Answer::Listing(listing) => listing.objects.iter().for_each(check_object),
            Answer::Failed(failure) => check(&failure.text),
            Answer::Added(_) => {}
        },
    }
    let line = encode(&message).unwrap();
    assert_eq!(decode::<ToClient>(&line).unwrap(), message);
});
