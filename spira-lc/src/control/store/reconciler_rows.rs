//! The reconciler engine's record: `reconciler/rows/<row>`, one row per gap a step was taken on.
//! The value holds the row's own name beside its record, so a name that is not a key component survives.

use serde_json::{json, Value};
use state_store::{Backend, Object, Request, Result, Selector, Txn};

use super::{sub_request, Store};
use crate::control::keys;

impl<B: Backend> Store<B> {
    /// Every kept record as `{"row": <name>, "record": <record>}`, in key order.
    pub fn reconciler_rows(&self) -> Result<Vec<Value>> {
        let (items, _) = self
            .contract()
            .list(&[keys::RECONCILER_ROWS], &Selector::Everything)?;
        Ok(items.into_iter().map(|i| i.value.data).collect())
    }

    pub fn reconciler_row_put(&self, row: &str, record: Value, req: &Request) -> Result<()> {
        let t = Txn::new().put(
            &keys::reconciler_row(row),
            Object::new(json!({ "row": row, "record": record })),
        );
        self.contract()
            .txn(&t, &sub_request(req, "reconciler-row-put", Value::Null))?;
        Ok(())
    }

    /// Removes the record; an absent one is already gone.
    pub fn reconciler_row_delete(&self, row: &str, req: &Request) -> Result<()> {
        let key = keys::reconciler_row(row);
        if self.contract().get(&key)?.is_none() {
            return Ok(());
        }
        self.contract().txn(
            &Txn::new().delete(&key),
            &sub_request(req, "reconciler-row-delete", Value::Null),
        )?;
        Ok(())
    }
}
