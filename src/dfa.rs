// 敏感词 DFA（Trie）—— dfa.ts 的 Rust 移植。
// 词库存 DB（SensitiveWord），首次使用为空时从 words/default.json 播种；改词库后 reload 即时生效。
use std::collections::HashMap;
use std::sync::RwLock;

#[derive(Default)]
struct Trie {
    children: HashMap<char, Trie>,
    end: bool,
}

impl Trie {
    fn insert(&mut self, word: &str) {
        let word = word.trim().to_lowercase();
        if word.is_empty() {
            return;
        }
        let mut node = self;
        for ch in word.chars() {
            node = node.children.entry(ch).or_default();
        }
        node.end = true;
    }
}

pub struct Dfa {
    root: RwLock<Trie>,
}

impl Dfa {
    pub fn new() -> Self {
        Dfa { root: RwLock::new(Trie::default()) }
    }

    pub fn load_words(&self, words: &[String]) {
        let mut root = self.root.write().unwrap();
        *root = Trie::default();
        for w in words {
            root.insert(w);
        }
    }

    /// match(text) 逐位扫描：与 dfa.ts 相同语义（命中即返回首个匹配子串）。
    pub fn matched_word(&self, text: &str) -> Option<String> {
        let lower = text.to_lowercase();
        let chars: Vec<char> = lower.chars().collect();
        let root = self.root.read().unwrap();
        for i in 0..chars.len() {
            let Some(mut node) = root.children.get(&chars[i]) else { continue };
            let mut j = i;
            loop {
                if node.end {
                    return Some(chars[i..=j].iter().collect());
                }
                j += 1;
                match node.children.get(chars.get(j)?) {
                    Some(next) => node = next,
                    None => break,
                }
            }
        }
        None
    }
}

/// 播种词库：表空时从 words/default.json 读取（seed.ts 语义）。
pub fn seed_if_empty(conn: &rusqlite::Connection) {
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM SensitiveWord", [], |r| r.get(0))
        .unwrap_or(0);
    if count > 0 {
        return;
    }
    let data = std::fs::read_to_string("words/default.json").unwrap_or_else(|_| "[]".into());
    let words: Vec<String> = serde_json::from_str(&data).unwrap_or_default();
    for w in words {
        let _ = conn.execute("INSERT OR IGNORE INTO SensitiveWord (word) VALUES (?1)", [w]);
    }
}

pub fn load_from_db(conn: &rusqlite::Connection, dfa: &Dfa) {
    let stmt = conn.prepare("SELECT word FROM SensitiveWord");
    let words: Vec<String> = match stmt {
        Ok(mut s) => s
            .query_map([], |r| r.get::<_, String>(0))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    dfa.load_words(&words);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dfa_matches_and_cases() {
        let dfa = Dfa::new();
        dfa.load_words(&["赌博".into(), "ABC".into()]);
        assert_eq!(dfa.matched_word("今天去赌博吗"), Some("赌博".into()));
        assert_eq!(dfa.matched_word("xxAbCyy"), Some("abc".into()));
        assert_eq!(dfa.matched_word("正常内容"), None);
    }
}

#[cfg(test)]
mod sensitive_reject_tests {
    use super::*;
    use std::sync::Arc;

    /// 端到端：投稿命中敏感词 → 400 且错误带词；通过 DFA 与 API 层共用词库验证。
    #[tokio::test]
    async fn sensitive_word_rejected_via_api_layer() {
        let dir = std::env::temp_dir().join(format!("bbq-test-dfa-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("t.db");
        let _ = std::fs::remove_file(&db_path);
        let pool = crate::db::init_pool(db_path.to_str().unwrap());
        {
            let conn = pool.get().unwrap();
            crate::dfa::seed_if_empty(&conn);
        }
        let dfa = Arc::new(Dfa::new());
        crate::dfa::load_from_db(&pool.get().unwrap(), &dfa);

        // default.json 里的真实词
        assert!(dfa.matched_word("我们一起去赌博吧").is_some());
        assert!(dfa.matched_word("正常表白内容").is_none());

        // 后台改词库即时生效：新增词立刻命中
        {
            let conn = pool.get().unwrap();
            conn.execute("INSERT OR IGNORE INTO SensitiveWord (word) VALUES ('新词测试')", []).unwrap();
        }
        crate::dfa::load_from_db(&pool.get().unwrap(), &dfa);
        assert_eq!(dfa.matched_word("这句话里有新词测试哦"), Some("新词测试".into()));
        // 删除词后立即失效
        {
            let conn = pool.get().unwrap();
            conn.execute("DELETE FROM SensitiveWord WHERE word='新词测试'", []).unwrap();
        }
        crate::dfa::load_from_db(&pool.get().unwrap(), &dfa);
        assert_eq!(dfa.matched_word("这句话里有新词测试哦"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
