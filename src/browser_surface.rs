use gpui::{AnyElement, App, IntoElement, Window, div};
use herdr_shell::{ComponentArgs, HostValue};

#[cfg(target_os = "linux")]
mod accessibility;
#[cfg(target_os = "linux")]
mod frames;
#[cfg(target_os = "linux")]
mod keys;
#[cfg(target_os = "linux")]
mod outbox;
#[cfg(target_os = "linux")]
mod surface;

pub const CONTEXT: &str = "BrowserSurface";

pub fn version() -> u32 {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) { browser_surface::VERSION } else { 0 }
}

#[cfg(not(target_os = "linux"))]
pub fn component(_: ComponentArgs<'_>, _: &mut Window, _: &mut App) -> AnyElement {
    div().into_any_element()
}

#[cfg(target_os = "linux")]
pub fn component(args: ComponentArgs<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    match binding(args.props()).filter(|_| version() != 0) {
        Some((binding, wishes)) => surface::view(args.id(), binding, wishes, window, cx),
        None => div().into_any_element(),
    }
}

#[cfg(target_os = "linux")]
fn binding(props: &HostValue) -> Option<(surface::Binding, surface::Wishes)> {
    let HostValue::Object(props) = props else { return None };
    let prop = |name: &str| props.iter().find(|(key, _)| key == name).map(|(_, value)| value);
    let (HostValue::Str(handle), HostValue::Str(pane), HostValue::Number(generation)) = (prop("handle")?, prop("pane")?, prop("generation")?) else {
        return None;
    };
    if !(0.0..=9_007_199_254_740_991.0).contains(generation) || generation.fract() != 0. {
        return None;
    }
    let wishes = surface::Wishes {
        keyboard: match prop("keyboard") {
            Some(HostValue::Number(asked)) => *asked,
            _ => 0.,
        },
        covered: prop("covered").and_then(HostValue::as_bool).unwrap_or(false),
    };
    let binding = surface::Binding { handle: handle.parse().ok()?, pane: pane.to_string(), generation: *generation as u64 };
    Some((binding, wishes))
}
