//! Classic script execution and browser console output.

mod v8;

/// A JavaScript isolate and its persistent page context.
pub struct Runtime(v8::Runtime);

impl Runtime {
    /// Create a runtime on the current thread.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Runtime {
        Runtime(v8::Runtime::new())
    }

    /// Run a classic script with `url` as its resource name.
    /// Log uncaught exceptions as `Uncaught <message>` and return the message.
    pub fn run_classic(&mut self, source: &str, url: &str) -> Result<(), String> {
        self.0.run_classic(source, url)
    }

    /// Drain console lines, oldest first.
    pub fn take_console(&mut self) -> Vec<String> {
        self.0.take_console()
    }
}

#[cfg(test)]
mod tests;
