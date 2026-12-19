use super::*;
use std::cell::{Cell, RefCell};

#[derive(Default)]
struct Fixture {
    items: RefCell<Vec<(Attributes, Zeroizing<Vec<u8>>)>>,
    locked: Cell<bool>,
    incomplete: Cell<bool>,
    external_change: Cell<bool>,
    secret_reads: Cell<usize>,
}

impl CollectionApi for Fixture {
    type Item = usize;
    async fn search(&self, query: &Attributes) -> Result<Vec<usize>> {
        assert_eq!(query.get("application").map(String::as_str), Some(APP));
        assert!(query.contains_key("profile"));
        Ok(self
            .items
            .borrow()
            .iter()
            .enumerate()
            .filter_map(|(index, (attrs, _))| {
                query
                    .iter()
                    .all(|(key, v)| attrs.get(key) == Some(v))
                    .then_some(index)
            })
            .collect())
    }
    async fn locked(&self, _item: Option<&usize>) -> Result<bool> {
        Ok(self.locked.get())
    }
    async fn attrs(&self, item: &usize) -> Result<Attributes> {
        Ok(self.items.borrow()[*item].0.clone())
    }
    async fn bytes(&self, item: &usize) -> Result<Zeroizing<Vec<u8>>> {
        self.secret_reads.set(self.secret_reads.get() + 1);
        Ok(self.items.borrow()[*item].1.clone())
    }
    async fn batch(&self, selected: &[usize]) -> Result<Vec<Zeroizing<Vec<u8>>>> {
        let items = self.items.borrow();
        let mut values: Vec<_> = selected.iter().map(|i| items[*i].1.clone()).collect();
        if self.incomplete.get() {
            values.pop();
        }
        drop(items);
        if self.external_change.replace(false) {
            let added = attributes("fixture", Some("prefix/external"));
            self.items
                .borrow_mut()
                .push((added, Zeroizing::new(vec![])));
        }
        Ok(values)
    }
    async fn set(&self, item: &usize, record: &[u8]) -> Result<()> {
        self.items.borrow_mut()[*item].1 = Zeroizing::new(record.to_vec());
        Ok(())
    }
    async fn create(&self, attrs: &Attributes, record: &[u8]) -> Result<()> {
        let mut items = self.items.borrow_mut();
        items.retain(|(found, _)| found != attrs);
        items.push((attrs.clone(), Zeroizing::new(record.to_vec())));
        Ok(())
    }
    async fn remove(&self, item: &usize) -> Result<()> {
        self.items.borrow_mut().remove(*item);
        Ok(())
    }
}

#[test]
fn incomplete_or_locked_mask_batches_fail_without_returning_a_subset() {
    futures_lite::future::block_on(async {
        let service = Fixture::default();
        let items = Items::new(&service, "fixture");
        items.write("prefix/a", b"one").await.unwrap();
        items.write("prefix/b", b"two").await.unwrap();
        assert_eq!(items.records("prefix/").await.unwrap().len(), 2);
        service.incomplete.set(true);
        assert!(matches!(
            items.records("prefix/").await,
            Err(Error::Unavailable)
        ));
        service.incomplete.set(false);
        service.external_change.set(true);
        assert!(matches!(
            items.records("prefix/").await,
            Err(Error::Unavailable)
        ));
        service.locked.set(true);
        assert!(matches!(items.records("prefix/").await, Err(Error::Locked)));
        assert!(matches!(items.records("absent/").await, Err(Error::Locked)));
    });
}

#[test]
fn only_an_owner_initiated_mutation_may_display_a_prompt() {
    futures_lite::future::block_on(async {
        let dismissed = Cell::new(false);
        let shown = Cell::new(false);
        let cancel = || async {
            dismissed.set(true);
            Ok(())
        };
        let show = || async {
            shown.set(true);
            Ok(())
        };
        assert!(matches!(
            choose_prompt(Interaction::Silent, cancel(), show()).await,
            Err(Error::InteractionRequired)
        ));
        assert!(dismissed.get() && !shown.get());
        dismissed.set(false);
        choose_prompt(Interaction::OwnerInitiated, cancel(), show())
            .await
            .unwrap();
        assert!(!dismissed.get() && shown.get());
    });
}

#[test]
fn listing_locked_items_reads_only_metadata_and_stays_in_the_profile() {
    futures_lite::future::block_on(async {
        let service = Fixture::default();
        let scope = Items::new(&service, "profile-a");
        scope
            .write("provider/name", b"fixture-private-bytes")
            .await
            .unwrap();
        scope.write("provider/name", b"replacement").await.unwrap();
        Items::new(&service, "profile-b")
            .write("provider/misleading", b"other")
            .await
            .unwrap();
        assert_eq!(
            scope
                .read("provider/name")
                .await
                .unwrap()
                .unwrap()
                .as_slice(),
            b"replacement"
        );
        service.locked.set(true);
        assert!(matches!(
            scope.read("provider/name").await,
            Err(Error::Locked)
        ));
        assert_eq!(scope.list("provider/").await.unwrap(), ["provider/name"]);
        assert_eq!(service.secret_reads.get(), 1);
        assert!(matches!(
            scope.delete("provider/name").await,
            Err(Error::Locked)
        ));
        service.locked.set(false);
        assert!(scope.delete("provider/name").await.unwrap());
        assert!(!scope.delete("provider/name").await.unwrap());
    });
}
