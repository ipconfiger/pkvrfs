use std::path::Path;

pub fn evaluate_switch_contents(content: Option<&str>) -> (bool, bool) {
    match content {
        None => (true, true),
        Some(c) => match c.trim() {
            "read" => (false, true),
            "write" => (true, false),
            _ => (false, false),
        },
    }
}

pub fn read_switch_file(path: &Path) -> (bool, bool) {
    match std::fs::read_to_string(path) {
        Ok(c) => evaluate_switch_contents(Some(&c)),
        Err(_) => (true, true),
    }
}

#[cfg(test)]
#[path = "tests/flags.rs"]
mod tests;
