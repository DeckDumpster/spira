//! The bias: one row, `bias/current`, the operator's order of groups.

use spira_store::bias::Bias;
use state_store::{Backend, Compare, Error, Object, Request, Result, Txn};

use super::{sub_request, Read, Store, MERGE_ATTEMPTS};
use crate::control::keys;
use crate::control::records::encode;

impl<B: Backend> Store<B> {
    pub fn bias(&self) -> Result<Option<Read<Bias>>> {
        Ok(self.read::<Bias>(keys::BIAS_CURRENT, None)?.map(|(r, _)| r))
    }

    /// Replaces the whole list, answering the bias it replaced.
    pub fn set_bias(&self, bias: &Bias, req: &Request) -> Result<Option<Bias>> {
        self.write_bias(Some(bias), "set", req)
    }

    /// Removes the row, answering what it held.
    pub fn clear_bias(&self, req: &Request) -> Result<Option<Bias>> {
        self.write_bias(None, "clear", req)
    }

    fn write_bias(&self, next: Option<&Bias>, part: &str, req: &Request) -> Result<Option<Bias>> {
        for attempt in 0..MERGE_ATTEMPTS {
            let was = self.bias()?;
            let t = Txn::new().when(Compare::ModRev(
                keys::BIAS_CURRENT.into(),
                was.as_ref().map(|b| b.mod_rev),
            ));
            let t = match next {
                Some(b) => t.put(keys::BIAS_CURRENT, Object::new(encode(b)?)),
                None if was.is_none() => return Ok(None),
                None => t.delete(keys::BIAS_CURRENT),
            };
            let sub = format!("{part}/{attempt}");
            if self
                .contract
                .txn(&t, &sub_request(req, &sub, Default::default()))?
                .succeeded
            {
                return Ok(was.map(|b| b.value));
            }
        }
        Err(Error::Backend(format!(
            "lost {MERGE_ATTEMPTS} races in a row"
        )))
    }
}
