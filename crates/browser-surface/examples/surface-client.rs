#[cfg(target_os = "linux")]
fn main() {
    use browser_surface::{Handle, ToHelper, ToRenderer, VERSION, channel::Channel, memory::Reader, message::Geometry};
    use serde_json::{Value, json};
    use std::{io::BufRead, sync::Arc};

    let mut words = std::env::args().skip(1);
    let mut word = || words.next().expect("usage: surface-client HANDLE PANE GENERATION WIDTH HEIGHT SCALE");
    let handle: Handle = word().parse().expect("a handle");
    let pane = word();
    let generation = word().parse().expect("a generation");
    let geometry = Geometry { width: word().parse().expect("a width"), height: word().parse().expect("a height"), scale: word().parse().expect("a scale") };
    let say = |value: Value| println!("{value}");

    let Ok(channel) = Channel::connect(&handle.socket().expect("a runtime directory")) else { return say(json!({ "type": "closed" })) };
    let channel = Arc::new(channel);
    let _ = channel.send(&ToHelper::Hello { version: VERSION, handle: handle.as_str().into(), pane, generation, surface: 1, geometry }, None);

    let commands = channel.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if let Ok(message) = serde_json::from_str::<Value>(&line) {
                let _ = commands.send(&message, None);
            }
        }
        commands.close();
    });

    let mut buffer = Vec::new();
    let mut reader = None;
    while let Ok(Some((message, fd))) = channel.receive::<ToRenderer>(&mut buffer) {
        match message {
            ToRenderer::Buffers { layout, .. } => {
                reader = fd.and_then(|fd| Reader::open(&fd, layout).ok());
                say(json!({ "type": "buffers", "width": layout.width, "height": layout.height, "mapped": reader.is_some() }));
            }
            ToRenderer::Frame { surface, sequence, slot, damage, .. } => {
                let corner = reader.as_ref().and_then(|reader: &Reader| reader.slot(slot)).map(|pixels| pixels[..4].to_vec());
                say(json!({ "type": "frame", "surface": surface, "sequence": sequence, "damage": damage, "corner": corner }));
                let _ = channel.send(&ToHelper::Release { surface, slot }, None);
            }
            other => say(serde_json::to_value(other).expect("a message")),
        }
    }
    say(json!({ "type": "closed" }));
}

#[cfg(not(target_os = "linux"))]
fn main() {}
