//! What may leave the machine. Command lines carry passwords, tokens, URLs
//! with credentials and inline code in forms no pattern list can catch, so
//! the AI never sees argument values: only program names, subcommands, flag
//! names, code file names and a count of everything else.

const CODE_EXTENSIONS: &[&str] = &[
    ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".py", ".rs", ".go", ".rb", ".sh", ".jar",
];

const KNOWN_WORDS: &[&str] = &[
    "run",
    "exec",
    "test",
    "related",
    "install",
    "add",
    "dev",
    "start",
    "build",
    "serve",
    "watch",
    "preview",
    "typecheck",
    "lint",
    "dlx",
    "x",
    "emulators:start",
    "vitest",
    "jest",
    "tsc",
    "tsx",
    "next",
    "vite",
    "playwright",
    "node",
    "python",
    "python3",
    "pnpm",
    "npm",
    "npx",
    "yarn",
    "bun",
    "deno",
    "cargo",
    "go",
    "docker",
    "make",
];

const SEPARATORS: &[&str] = &["|", "||", "&&", ";"];

fn basename(word: &str) -> &str {
    word.trim_end_matches('/').rsplit('/').next().unwrap_or(word)
}

fn is_plain(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn code_file_name(word: &str) -> Option<&str> {
    if word.contains(['=', ':', '@', '?', '#', '\'', '"']) {
        return None;
    }
    let name = basename(word);
    (CODE_EXTENSIONS.iter().any(|ext| name.ends_with(ext)) && is_plain(name, 80)).then_some(name)
}

/// A value-free description of a command line, e.g.
/// `pnpm exec vitest run --config [3 other args]`.
pub fn summarize_command(command: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut others = 0usize;
    let mut expect_program = true;
    let flush_others = |out: &mut Vec<String>, others: &mut usize| {
        if *others > 0 {
            out.push(format!("[{} other arg{}]", others, if *others == 1 { "" } else { "s" }));
            *others = 0;
        }
    };
    let words: Vec<&str> = command.split_whitespace().collect();
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        i += 1;
        if SEPARATORS.contains(&w) {
            flush_others(&mut out, &mut others);
            out.push(w.to_string());
            expect_program = true;
            continue;
        }
        if expect_program {
            expect_program = false;
            let name = basename(w);
            if is_plain(name, 40) {
                out.push(name.to_string());
            } else {
                others += 1;
            }
            continue;
        }
        if let Some(flag) = w.strip_prefix('-') {
            // A single-dash flag can carry its value attached (`-phunter2`), so only
            // its letter is kept; a `--long` name is chosen by the program, not the user.
            let name = if flag.starts_with('-') {
                w.split('=').next().unwrap_or(w)
            } else {
                &w[..w.char_indices().nth(2).map_or(w.len(), |(i, _)| i)]
            };
            if matches!(name, "-e" | "--eval" | "-c" | "--command" | "-p" | "--print") && flag.len() <= 7 {
                flush_others(&mut out, &mut others);
                out.push(format!("{name} <code or value>"));
                // Everything up to the next separator belongs to the inline value.
                while i < words.len() && !SEPARATORS.contains(&words[i]) {
                    i += 1;
                }
                continue;
            }
            if is_plain(name.trim_start_matches('-'), 40) {
                flush_others(&mut out, &mut others);
                out.push(name.to_string());
            } else {
                others += 1;
            }
            continue;
        }
        if KNOWN_WORDS.contains(&w) {
            flush_others(&mut out, &mut others);
            out.push(w.to_string());
        } else if let Some(name) = code_file_name(w) {
            flush_others(&mut out, &mut others);
            out.push(name.to_string());
        } else {
            others += 1;
        }
    }
    flush_others(&mut out, &mut others);
    let joined = out.join(" ");
    if joined.chars().count() > 160 {
        format!("{}…", joined.chars().take(160).collect::<String>())
    } else {
        joined
    }
}

/// Keeps text built only from names (owners, kinds, projects) within plain characters.
pub fn plain_label(label: &str) -> String {
    label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " .@_-()%/:".contains(c) {
                c
            } else {
                '?'
            }
        })
        .take(120)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::summarize_command as s;

    const SECRETS: &[&str] = &[
        "hunter2",
        "ghtoken123",
        "abc.def.ghi",
        "plainsecretvalue",
        "u:p@h",
        "admin",
    ];

    #[test]
    fn never_lets_argument_values_through() {
        let cases = [
            "psql postgresql://admin:hunter2@db.internal:5432/app",
            "curl -H Authorization: Bearer abc.def.ghi https://x",
            "node server.js --password hunter2",
            "env DATABASE_URL=postgres://u:p@h/db node x",
            "tool --token=hunter2",
            "app -p hunter2pass",
            "git clone https://user:ghtoken123@github.com/x/y",
            "node -e \"const key='plainsecretvalue'\"",
            "sh -c 'export TOKEN=hunter2 && run'",
            "mysql -uadmin -phunter2 db",
        ];
        for c in cases {
            let out = s(c);
            for secret in SECRETS {
                assert!(!out.contains(secret), "{c:?} leaked {secret:?} in {out:?}");
            }
        }
    }

    #[test]
    fn keeps_what_a_diagnosis_needs() {
        assert_eq!(s("pnpm exec vitest run"), "pnpm exec vitest run");
        assert_eq!(
            s("pnpm exec vitest run --config ../vitest.config.mts src/a.test.ts src/b.test.ts"),
            "pnpm exec vitest run --config vitest.config.mts a.test.ts b.test.ts"
        );
        assert_eq!(
            s("/opt/node/bin/node --import /w/node_modules/tsx/dist/loader.mjs /w/server/bridge.ts 0"),
            "node --import loader.mjs bridge.ts [1 other arg]"
        );
        assert_eq!(s("node -e \"setInterval(() => {}, 1000)\""), "node -e <code or value>");
        assert_eq!(s("vitest run 2>&1 | tail -5"), "vitest run [1 other arg] | tail -5");
    }
}
