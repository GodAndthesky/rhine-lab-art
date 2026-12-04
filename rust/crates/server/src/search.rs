//! 站内搜索：复刻 `scripts/server.mjs` 里 `assistant()` 的 `createRun` 打分逻辑。
//!
//! 原实现每读一次请求都 `JSON.parse` 一次 `projects-dev.json`；这里改成启动时读一次、
//! 之后只做纯内存打分。行为必须逐字段一致——测试里有 Node 版实测的 golden 值。

use std::path::Path;

use serde::{Deserialize, Serialize};

/// `remote/cms/projects-dev.json` 里单个项目的字段子集。多出来的字段忽略。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Project {
    pub slug: String,
    pub name: String,
    #[serde(default, rename = "clientName")]
    pub client_name: String,
    #[serde(default)]
    pub tags: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub priority: i64,
}

/// 中文 → 英文关键词替换表。顺序与原版一致（原版按数组顺序 `replaceAll`）。
const TRANSLATIONS: &[(&str, &str)] = &[
    ("起点", "origin"),
    ("名字", "a name"),
    ("裂隙", "fracture"),
    ("美梦", "the dream"),
    ("受试者", "the subjects"),
    ("梦醒", "awakening"),
    ("天际", "horizon"),
    ("交会", "intersection"),
    ("升空", "ascent"),
    ("分离", "parting"),
    ("晨曦", "daybreak"),
    ("远行", "farewell"),
    ("归属", "belonging"),
    ("此后", "the way forward"),
    ("克丽斯腾", "kristen"),
    ("赫默", "silence"),
    ("塞雷娅", "saria"),
    ("伊芙利特", "ifrit"),
    ("多萝西", "dorothy"),
];

/// 原版停用词表。
const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "looking", "show", "what", "are", "you", "some", "projects", "can",
    "please",
];

/// 已加载的检索索引。
#[derive(Debug, Clone)]
pub struct Archive {
    projects: Vec<Project>,
    /// 每个项目的预计算小写字段（原版每次请求重新拼，这里预计算省掉重复工作）。
    haystacks: Vec<String>,
}

impl Archive {
    /// 从 `projects-dev.json` 载入。
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        Self::from_json(&text)
    }

    /// 从 JSON 文本载入。项目顺序保持文件原序，与原版 `projects` 数组一致。
    pub fn from_json(text: &str) -> Result<Self, String> {
        let projects: Vec<Project> =
            serde_json::from_str(text).map_err(|error| error.to_string())?;
        let haystacks = projects
            .iter()
            .map(|project| {
                format!(
                    "{} {} {} {}",
                    project.name, project.client_name, project.tags, project.description
                )
                .to_lowercase()
            })
            .collect();
        Ok(Self {
            projects,
            haystacks,
        })
    }

    /// 项目数。
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.projects.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.projects.is_empty()
    }

    /// 按 slug 找项目。
    pub fn by_slug(&self, slug: &str) -> Option<&Project> {
        self.projects.iter().find(|project| project.slug == slug)
    }

    /// 复刻原版 `createRun`：返回排序后的第一个 slug。
    ///
    /// 原版逻辑逐句对照：
    /// ```js
    /// let query = thread.query.toLowerCase();
    /// translations.forEach(([a, b]) => { query = query.replaceAll(a, b); });
    /// const terms = query.match(/[a-z0-9]+/g)?.filter(x => x.length > 2 && !STOP.includes(x)) || [];
    /// const ranked = projects.map(project => {
    ///   const fields = `${name} ${clientName} ${tags} ${description}`.toLowerCase();
    ///   return { project, score: terms.reduce((n, term) =>
    ///     n + (fields.includes(term) ? (project.name.toLowerCase().includes(term) ? 5 : 1) : 0), 0) };
    /// }).sort((a, b) => b.score - a.score || a.project.priority - b.project.priority);
    /// thread.project = ranked[0].project;
    /// return json(res, { slug: thread.project.slug });
    /// ```
    ///
    /// 注意 `Array.prototype.sort` 在 V8 里是稳定的，且 `b - a` 对 NaN 的处理与
    /// Rust 的 `partial_cmp` 不同；这里项目的 score/priority 都是有限整数，不受影响。
    pub fn rank(&self, query: &str) -> Option<&Project> {
        if self.projects.is_empty() {
            return None;
        }
        let mut lowered = query.to_lowercase();
        for (chinese, english) in TRANSLATIONS {
            if lowered.contains(chinese) {
                lowered = lowered.replace(chinese, english);
            }
        }
        let terms = tokenize(&lowered);

        let mut ranked: Vec<(usize, &Project)> = self
            .projects
            .iter()
            .enumerate()
            .map(|(index, project)| {
                let fields = &self.haystacks[index];
                let name_lower = project.name.to_lowercase();
                let mut score = 0usize;
                for term in &terms {
                    if fields.contains(term.as_str()) {
                        score += if name_lower.contains(term.as_str()) {
                            5
                        } else {
                            1
                        };
                    }
                }
                (score, project)
            })
            .collect();

        // score 降序，priority 升序；完全相同的再按原始顺序（Rust 的 sort_by 是稳定的）。
        ranked.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.priority.cmp(&right.1.priority))
        });
        ranked.first().map(|(_, project)| *project)
    }
}

/// `/[a-z0-9]+/g` 的等价实现：连续的小写字母与数字，过滤长度 ≤ 2 与停用词。
fn tokenize(lowered: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    for character in lowered.chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            current.push(character);
        } else if !current.is_empty() {
            push_term(&mut terms, &mut current);
        }
    }
    if !current.is_empty() {
        push_term(&mut terms, &mut current);
    }
    terms
}

fn push_term(terms: &mut Vec<String>, current: &mut String) {
    // 原版 `x.length > 2` 是 JS 字符串长度；这里 token 全为 ASCII，字节数即长度。
    if current.len() > 2 && !STOP_WORDS.contains(&current.as_str()) {
        terms.push(std::mem::take(current));
    } else {
        current.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实项目的精简副本，字段与 `public/remote/cms/projects-dev.json` 一致。
    fn sample() -> Archive {
        Archive::from_json(
            r#"[
          {"slug":"origin","name":"Origin","clientName":"RHINE LAB / ARCHIVE 01","tags":"Vision, Kristen","description":"Different dreams once shared a single address. Kristen looks toward a sky whose limits she refuses to accept. What begins as a question becomes an institution. / Lone Trail: CW-10 END.","priority":1},
          {"slug":"the-dream","name":"The Dream","clientName":"RHINE LAB / ARCHIVE 04","tags":"Dream, Dorothy","description":"What if pain could be kept outside a dream? Dorothy imagines a refuge for people whose lives have been made expendable.","priority":4},
          {"slug":"daybreak","name":"Daybreak","clientName":"RHINE LAB / ARCHIVE 11","tags":"Life, Dorothy","description":"A pause in the ascent: morning returns us to the world below. This memory from Dorothy's Vision asks what remains worth protecting, even while someone reaches for the stars. / Dorothy's Vision: DV-8 BEG.","priority":11},
          {"slug":"belonging","name":"Belonging","clientName":"RHINE LAB / ARCHIVE 13","tags":"Life, Muelsyse","description":"Those who remain must also find a way forward. Belonging is neither a perfect institution nor a sealed refuge; it is the possibility of being understood by another person. / Lone Trail: CW-ST-3.","priority":13},
          {"slug":"a-name","name":"A Name","clientName":"RHINE LAB / ARCHIVE 02","tags":"Life, Ifrit, Silence","description":"She has a name, and a future of her own. In the space between Silence and Ifrit, research acquires a responsibility that no result can erase. / Lone Trail: CW-9 END.","priority":2},
          {"slug":"the-way-forward","name":"The Way Forward","clientName":"RHINE LAB / ARCHIVE 14","tags":"Life, Silence, Saria","description":"The future also begins with a hand offered to someone beside you. After the ascent, Silence and Saria bring the exhibition back to a human scale: care, consequence, and the work that continues. / Lone Trail: CW-ST-3.","priority":14},
          {"slug":"parting","name":"Parting","clientName":"RHINE LAB / ARCHIVE 10","tags":"Sky, Saria, Kristen","description":"To have travelled together is not to share the final destination. At the threshold, devotion and refusal can look like opposite forms of the same care. / Lone Trail: CW-10 BEG.","priority":10},
          {"slug":"ascent","name":"Ascent","clientName":"RHINE LAB / ARCHIVE 09","tags":"Sky, Kristen","description":"All eyes turn toward the same sky. An impossible machine rises on accumulated labor, sacrifice and belief. The dream is singular; its consequences are shared. / Lone Trail: CW-8 END.","priority":9}
        ]"#,
        )
        .expect("样本应能解析")
    }

    /// 这些断言全部来自对 Node 版 `server.mjs` 的真实请求（2026-12-03 实测）。
    #[test]
    fn golden_slugs_match_node_server() {
        let archive = sample();
        let cases = [
            ("晨曦", "daybreak"),
            ("origin", "origin"),
            ("kristen", "origin"),
            ("sky", "origin"),
            ("dream", "the-dream"),
            ("Belonging", "belonging"),
            ("a name", "a-name"),
            ("The Way Forward", "the-way-forward"),
            ("Parting", "parting"),
            ("Ascent", "ascent"),
            ("muelsyse", "belonging"),
            ("CPI", "origin"),
            ("✦", "origin"),
            ("", "origin"),
            ("xyzzy-nothing", "origin"),
        ];
        for (query, expected) in cases {
            let actual = archive.rank(query).map(|project| project.slug.as_str());
            assert_eq!(actual, Some(expected), "查询 {query:?} 应命中 {expected}");
        }
    }

    #[test]
    fn chinese_translation_runs_in_table_order() {
        // 「名字」→「a name」，然后分词得到 ["name"]（"a" 长度 1 被过滤）。
        let terms = tokenize("a name");
        assert_eq!(terms, vec!["name"]);
    }

    #[test]
    fn tokenizer_filters_short_and_stop_words() {
        assert_eq!(
            tokenize("can you show me some projects please"),
            Vec::<String>::new()
        );
        assert_eq!(tokenize("the dream"), vec!["dream"]);
        // "cw" 与 "st" 都只有 2 个字符，被 `length > 2` 过滤掉，只剩 "100"。
        assert_eq!(tokenize("CW-ST-3 100"), vec!["100"]);
    }

    #[test]
    fn priority_breaks_score_ties() {
        let archive = Archive::from_json(
            r#"[
              {"slug":"later","name":"Later","clientName":"x","tags":"y","description":"z","priority":9},
              {"slug":"earlier","name":"Earlier","clientName":"x","tags":"y","description":"z","priority":1}
            ]"#,
        )
        .expect("解析");
        // 无查询词 → 全部 0 分 → 按 priority 升序取第一个。
        assert_eq!(
            archive.rank("").map(|project| project.slug.as_str()),
            Some("earlier")
        );
    }

    #[test]
    fn name_hit_weighs_five_times_a_body_hit() {
        let archive = Archive::from_json(
            r#"[
              {"slug":"body","name":"Neutral","clientName":"x","tags":"y","description":"kristen kristen kristen","priority":1},
              {"slug":"name","name":"Kristen","clientName":"x","tags":"y","description":"none","priority":2}
            ]"#,
        )
        .expect("解析");
        // body 命中 3 次 × 1 分 = 3；name 命中 1 次 × 5 分 = 5。
        assert_eq!(
            archive.rank("kristen").map(|project| project.slug.as_str()),
            Some("name")
        );
    }

    #[test]
    fn empty_archive_returns_none() {
        let archive = Archive::from_json("[]").expect("解析");
        assert!(archive.rank("anything").is_none());
        assert!(archive.is_empty());
    }
}
