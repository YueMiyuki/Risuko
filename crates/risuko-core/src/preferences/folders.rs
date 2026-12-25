pub const MAX_HISTORY_DIRECTORIES: usize = 5;

pub fn record_history_directory(list: &mut Vec<String>, dir: &str) {
    let dir = dir.trim();
    if dir.is_empty() {
        return;
    }
    list.retain(|item| item != dir);
    list.insert(0, dir.to_string());
    list.truncate(MAX_HISTORY_DIRECTORIES);
}

pub fn remove_history_directory(list: &mut Vec<String>, dir: &str) {
    let dir = dir.trim();
    if !dir.is_empty() {
        list.retain(|item| item != dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_history_keeps_the_newest_five() {
        let mut history = Vec::new();
        for i in 0..8 {
            record_history_directory(&mut history, &format!("/d/{i}"));
        }
        assert_eq!(history.len(), MAX_HISTORY_DIRECTORIES);
        assert_eq!(history[0], "/d/7");
        remove_history_directory(&mut history, "/d/7");
        assert_eq!(history.len(), MAX_HISTORY_DIRECTORIES - 1);
    }
}
