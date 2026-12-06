//! A compiled plugin registry shared by capability-specific adapters.

pub(crate) trait Plugin {
    fn id(&self) -> &'static str;

    fn revision(&self) -> u32 {
        1
    }
}

pub(crate) struct Registry<'a, T: ?Sized>(pub(crate) &'a [&'a T]);

impl<'a, T: Plugin + ?Sized> Registry<'a, T> {
    pub(crate) fn get(&self, id: &str) -> Option<&'a T> {
        self.0.iter().copied().find(|entry| entry.id() == id)
    }
}
