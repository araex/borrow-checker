#[cfg(debug_assertions)]
#[path = "../tests/support/fixture.rs"]
mod fixture_support;

#[cfg(debug_assertions)]
use fixture_support::fixture;
#[cfg(debug_assertions)]
use slint::ComponentHandle as _;

#[cfg(debug_assertions)]
fn capture() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let fixture_name = args
        .next()
        .ok_or_else(|| "usage: capture_fixture <fixture.json> <output.png>".to_string())?;
    let output = args
        .next()
        .ok_or_else(|| "usage: capture_fixture <fixture.json> <output.png>".to_string())?;
    if args.next().is_some() {
        return Err("usage: capture_fixture <fixture.json> <output.png>".to_string());
    }
    if let Some(parent) = std::path::Path::new(&output).parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }

    let app = fixture(&fixture_name);
    let app_handle = app.as_weak();
    let (sender, receiver) = std::sync::mpsc::channel();
    let capture_output = output.clone();
    slint::Timer::single_shot(std::time::Duration::from_millis(250), move || {
        let result = match app_handle.upgrade() {
            Some(app) => app
                .window()
                .take_snapshot()
                .map_err(|error| error.to_string())
                .and_then(|buffer| {
                    let image = image::RgbaImage::from_raw(
                        buffer.width(),
                        buffer.height(),
                        buffer.as_bytes().to_vec(),
                    )
                    .ok_or_else(|| "invalid snapshot buffer".to_string())?;
                    image
                        .save(&capture_output)
                        .map_err(|error| error.to_string())
                }),
            None => Err("window closed before capture".to_string()),
        };
        let quit_result = slint::quit_event_loop().map_err(|error| error.to_string());
        let _ = sender.send(result.and(quit_result));
    });

    app.run().map_err(|error| error.to_string())?;
    receiver.recv().map_err(|error| error.to_string())??;
    println!("screenshot saved to {output}");
    Ok(())
}

#[cfg(debug_assertions)]
fn main() {
    if let Err(error) = capture() {
        eprintln!("capture failed: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(debug_assertions))]
fn main() {
    eprintln!("capture_fixture requires a debug build");
    std::process::exit(2);
}
