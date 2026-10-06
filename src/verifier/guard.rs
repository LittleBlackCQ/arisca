use std::fmt::{Debug, Display, Formatter};

pub struct SizeGuard {
    max_terms: usize,
}

pub struct SizeLimitExceeded {
    pub size: usize,
    pub limit: usize,
}

impl SizeGuard {
    pub fn new(max_terms: usize) -> Self {
        Self { max_terms }
    }

    pub fn check(&self, size: usize) -> Result<(), SizeLimitExceeded> {
        if size > self.max_terms {
            Err(SizeLimitExceeded {
                size,
                limit: self.max_terms,
            })
        } else {
            Ok(())
        }
    }
}

impl Debug for SizeLimitExceeded {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result<(), std::fmt::Error> {
        write!(f, "{}", self)
    }
}
impl Display for SizeLimitExceeded {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result<(), std::fmt::Error> {
        write!(f, "Size limit {} exceeded.", self.limit)
    }
}

impl std::error::Error for SizeLimitExceeded {}
