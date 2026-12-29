use std::env;
use std::path::PathBuf;

/// Resolve the data directory using XDG rules on Linux and macOS.
///
/// Order: `NW_DATA_DIR` → `$XDG_DATA_HOME/nw` → `~/.local/share/nw`.
pub fn data_dir(override_dir: Option<&PathBuf>) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir.clone();
    }
    if let Ok(dir) = env::var("NW_DATA_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Ok(xdg) = env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("nw");
        }
    }
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".local")
        .join("share")
        .join("nw")
}

pub fn db_path(override_dir: Option<&PathBuf>) -> PathBuf {
    data_dir(override_dir).join("wiki.sqlite3")
}

pub fn dump_path(override_dir: Option<&PathBuf>) -> PathBuf {
    data_dir(override_dir).join("nethackwiki_current.xml.gz")
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn override_wins() {
        let _g = ENV_LOCK.lock().unwrap();
        let custom = PathBuf::from("/tmp/nw-test-data");
        assert_eq!(data_dir(Some(&custom)), custom);
        assert_eq!(db_path(Some(&custom)), custom.join("wiki.sqlite3"));
    }

    #[test]
    fn xdg_data_home() {
        let _g = ENV_LOCK.lock().unwrap();
        // Safety: serialized by ENV_LOCK for tests in this module.
        unsafe {
            env::remove_var("NW_DATA_DIR");
            env::set_var("XDG_DATA_HOME", "/tmp/xdg-data");
        }
        assert_eq!(data_dir(None), PathBuf::from("/tmp/xdg-data/nw"));
        unsafe {
            env::remove_var("XDG_DATA_HOME");
        }
    }
}
