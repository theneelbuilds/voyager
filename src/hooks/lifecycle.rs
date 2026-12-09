#[derive(Debug, Clone, Copy)]
pub enum HookEvent {
    PreTool,
    PostTool,
    SessionStart,
    SessionEnd,
}
pub struct Hooks;
impl Hooks {
    pub fn new() -> Self {
        Self
    }
}
impl Default for Hooks {
    fn default() -> Self {
        Self::new()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn constructs() {
        let _ = Hooks::default();
    }
}
