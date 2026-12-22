//! What to look for.

use mongodb::bson::{Bson, Document, doc};

/// Which documents. All conditions have to hold, and none are met by all documents.
///
/// ```
/// use ironwire_mongo::Filter;
/// let filter = Filter::new().eq("done", false).gte("price", 10).lt("price", 20);
/// ```
///
/// A field is a name in the program, with dots for one inside another
/// (`"address.city"`). A value is compared as it is: `{"$gt": ""}` from a client
/// finds only what is just that. There is no way to look for a pattern here, or
/// to have the database run a program; `Mongo::run` has all of the driver.
///
/// Only values of the same kind compare: `gt("price", 10)` finds no price that is
/// a text. Whole numbers and fractions are of one kind.
#[derive(Clone, Debug, Default)]
pub struct Filter(Vec<Document>);

impl Filter {
    pub fn new() -> Filter {
        Filter::default()
    }

    fn and(mut self, field: &'static str, operator: &str, value: Bson) -> Filter {
        self.0.push(doc! { field: { operator: value } });
        self
    }

    /// The field has this value, or is a list that has it. `Bson::Null` is also met
    /// by a document without the field.
    pub fn eq(self, field: &'static str, value: impl Into<Bson>) -> Filter {
        self.and(field, "$eq", value.into())
    }

    /// The field does not have this value; it may be missing.
    pub fn ne(self, field: &'static str, value: impl Into<Bson>) -> Filter {
        // `$ne` refuses a pattern, and this one is the same.
        self.and(field, "$not", Bson::Document(doc! { "$eq": value.into() }))
    }

    pub fn gt(self, field: &'static str, value: impl Into<Bson>) -> Filter {
        self.and(field, "$gt", value.into())
    }

    pub fn gte(self, field: &'static str, value: impl Into<Bson>) -> Filter {
        self.and(field, "$gte", value.into())
    }

    pub fn lt(self, field: &'static str, value: impl Into<Bson>) -> Filter {
        self.and(field, "$lt", value.into())
    }

    pub fn lte(self, field: &'static str, value: impl Into<Bson>) -> Filter {
        self.and(field, "$lte", value.into())
    }

    /// The field has one of these values. No values are met by no document.
    pub fn any_of<V: Into<Bson>>(mut self, field: &'static str, values: impl IntoIterator<Item = V>) -> Filter {
        // Not `$in`, which takes a pattern for a pattern.
        let each: Vec<Document> = values.into_iter().map(|it| doc! { field: { "$eq": it.into() } }).collect();
        self.0.push(if each.is_empty() {
            doc! { field: { "$in": [] } }
        } else {
            doc! { "$or": each }
        });
        self
    }

    pub(crate) fn into_document(self) -> Document {
        if self.0.is_empty() {
            doc! {}
        } else {
            doc! { "$and": self.0 }
        }
    }
}

/// Which of the documents that were found, and in what order.
///
/// Without an order the database gives them in any. If several can have the same
/// value, end with `sort_by("_id")`, or the same one can be on two pages.
#[derive(Clone, Debug)]
pub struct Page {
    pub(crate) limit: u32,
    pub(crate) skip: u64,
    pub(crate) sort: Document,
}

impl Page {
    /// The first `limit` of them. There is no default: they all go to memory.
    pub fn of(limit: u32) -> Page {
        Page { limit, skip: 0, sort: Document::new() }
    }

    /// Leaves out the first ones. The database still reads them, so for pages far in,
    /// use a condition on the last value seen.
    pub fn skip(mut self, skip: u64) -> Page {
        self.skip = skip;
        self
    }

    pub fn sort_by(mut self, field: &'static str) -> Page {
        self.sort.insert(field, 1);
        self
    }

    pub fn sort_by_descending(mut self, field: &'static str) -> Page {
        self.sort.insert(field, -1);
        self
    }
}
