use crate::error::QueryEvaluationError;
use crate::eval::CancellationToken;
use std::cell::Cell;
use std::rc::Rc;

/// What can stop an evaluation before its end
#[derive(Clone)]
pub struct Limits(Rc<LimitsInner>);

struct LimitsInner {
    cancellation_token: CancellationToken,
    /// Number of bytes that the operators can still use
    memory: Cell<usize>,
}

impl Limits {
    pub fn token(&self) -> &CancellationToken {
        &self.0.cancellation_token
    }

    pub fn new(cancellation_token: CancellationToken, memory: Option<usize>) -> Self {
        Self(Rc::new(LimitsInner {
            cancellation_token,
            memory: Cell::new(memory.unwrap_or(usize::MAX)),
        }))
    }

    pub fn ensure_alive(&self) -> Result<(), QueryEvaluationError> {
        if self.0.cancellation_token.is_cancelled() {
            Err(QueryEvaluationError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// The memory used by an operator. It is given back on drop.
pub struct UsedMemory {
    limits: Limits,
    bytes: usize,
}

impl UsedMemory {
    pub fn new(limits: &Limits) -> Self {
        Self {
            limits: limits.clone(),
            bytes: 0,
        }
    }

    pub fn add(&mut self, bytes: usize) -> Result<(), QueryEvaluationError> {
        let memory = &self.limits.0.memory;
        memory.set(
            memory
                .get()
                .checked_sub(bytes)
                .ok_or(QueryEvaluationError::MemoryLimit)?,
        );
        self.bytes += bytes;
        Ok(())
    }

    fn give_back(&mut self, bytes: usize) {
        let memory = &self.limits.0.memory;
        memory.set(memory.get() + bytes);
        self.bytes -= bytes;
    }

    /// Adds what the vector has grown since it had this capacity
    pub fn add_growth<T>(
        &mut self,
        vec: &Vec<T>,
        capacity: usize,
    ) -> Result<(), QueryEvaluationError> {
        self.change(capacity * size_of::<T>(), vec.capacity() * size_of::<T>())
    }

    /// A part of the memory gets larger or smaller
    pub fn change(&mut self, from: usize, to: usize) -> Result<(), QueryEvaluationError> {
        if from > to {
            self.give_back(from - to);
            return Ok(());
        }
        self.add(to - from)
    }

    /// They are written in steps because there might be hundreds of megabytes of them
    pub fn zeros(&mut self, len: usize) -> Result<Vec<u32>, QueryEvaluationError> {
        self.add(
            len.checked_mul(size_of::<u32>())
                .ok_or(QueryEvaluationError::MemoryLimit)?,
        )?;
        let mut zeros = Vec::with_capacity(len);
        while zeros.len() < len {
            self.ensure_alive()?;
            zeros.resize(len.min(zeros.len() + (1 << 16)), 0);
        }
        Ok(zeros)
    }

    pub fn ensure_alive(&self) -> Result<(), QueryEvaluationError> {
        self.limits.ensure_alive()
    }
}

impl Drop for UsedMemory {
    fn drop(&mut self) {
        self.give_back(self.bytes);
    }
}
