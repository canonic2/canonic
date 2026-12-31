//! Select the second visible Save button in a synthetic mobile observation.
use canonic_driver_kit::{Selector, device};
use serde_json::json;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let save = Selector::new("button").named("Save").nth(2).element()?;
    println!("Browser locator  {}", save.locator().selector()?);

    let button =
        |x| json!({"role":"button","label":"Save","frame":{"x":x,"y":40,"width":20,"height":20}});
    let screen = device::Screen {
        root: json!({"children":[button(10), button(70)]}),
        display: json!({"width":100,"height":100}),
        complete: true,
        truncated: false,
    };
    let matches = device::find(&screen, &save.mobile()?)?;
    let [second] = matches.as_slice() else {
        return Err("Expected one selected button".into());
    };
    let point = device::center(second)?;
    println!("Mobile center    ({}, {})", point.x, point.y);
    Ok(())
}
