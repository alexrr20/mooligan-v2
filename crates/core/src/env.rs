//! Settings from a `.env` file, for development.

/// Reads `.env` from the current directory or the nearest one above it into
/// the environment. Variables that are already set win. Call it first in
/// `main`, before other threads start and before arguments are parsed.
///
/// Debug builds only: a released app must not take its account server from
/// whatever directory it happens to be started in.
pub fn load_dotenv() {
    if !cfg!(debug_assertions) {
        return;
    }
    match dotenvy::dotenv() {
        Err(e) if !e.not_found() => eprintln!("can't read .env: {e}"),
        _ => {}
    }
}
