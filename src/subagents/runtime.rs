use std::time::Duration;

pub struct SubagentRuntime {
    pub max_depth: usize,
}
impl SubagentRuntime {
    pub fn new() -> Self {
        Self { max_depth: 1 }
    }
    pub fn run(&self, task: &str) -> String {
        format!(
            "subagent result: {}",
            task.chars().take(80).collect::<String>()
        )
    }
}
impl Default for SubagentRuntime {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn depth_default_one() {
        assert_eq!(SubagentRuntime::default().max_depth, 1);
    }
    #[test]
    fn returns_concise() {
        assert!(SubagentRuntime::default().run("hello").contains("hello"));
    }
}
