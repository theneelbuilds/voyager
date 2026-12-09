use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillMeta {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
}

pub struct SkillLoader {
    roots: Vec<PathBuf>,
}

impl SkillLoader {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots }
    }
    pub fn discover(&self) -> Vec<SkillMeta> {
        let mut out = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for root in &self.roots {
            if !root.is_dir() {
                continue;
            }
            if let Ok(entries) = fs::read_dir(root) {
                for entry in entries.flatten() {
                    let skill_md = entry.path().join("SKILL.md");
                    if skill_md.is_file() {
                        if let Ok(content) = fs::read_to_string(&skill_md) {
                            let (name, desc) = parse_meta(&content);
                            if seen.insert(skill_md.clone()) {
                                out.push(SkillMeta {
                                    name,
                                    description: desc,
                                    path: skill_md,
                                });
                            }
                        }
                    }
                }
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
    pub fn load(&self, meta: &SkillMeta) -> Option<String> {
        fs::read_to_string(&meta.path).ok()
    }
}

fn parse_meta(content: &str) -> (String, String) {
    let mut name = String::new();
    let mut desc = String::new();
    for line in content.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("name:") {
            name = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("description:") {
            desc = rest.trim().to_string();
        }
    }
    if name.is_empty() {
        name = "unnamed".to_string();
    }
    (name, desc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    #[test]
    fn discovers_skills() {
        let dir = TempDir::new("skills");
        let root = dir.path();
        let s = root.join("foo");
        std::fs::create_dir_all(&s).unwrap();
        std::fs::write(s.join("SKILL.md"), "name: foo\ndescription: bar\n").unwrap();
        let loader = SkillLoader::new(vec![root.to_path_buf()]);
        let metas = loader.discover();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].name, "foo");
    }
    #[test]
    fn no_duplicates() {
        let dir = TempDir::new("skills-dup");
        let root = dir.path();
        let s = root.join("foo");
        std::fs::create_dir_all(&s).unwrap();
        std::fs::write(s.join("SKILL.md"), "name: foo\ndescription: bar\n").unwrap();
        let loader = SkillLoader::new(vec![root.to_path_buf(), root.to_path_buf()]);
        assert_eq!(loader.discover().len(), 1);
    }
}
