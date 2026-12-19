//! Encrypted Secret Service operations. Listing reads item metadata alone.
use crate::{Error, Interaction, MAX_SECRET_LEN, Result};
use oo7::dbus::{Service, api};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zeroize::Zeroizing;

// Existing Secret Service items are addressed by this versioned on-disk identity.
const APP: &str = "org.skiff.credentials.v1";
type Attributes = HashMap<String, String>;
fn attributes(scope: &str, target: Option<&str>) -> Attributes {
    let mut attrs = HashMap::from([
        ("application".into(), APP.into()),
        ("profile".into(), scope.into()),
    ]);
    if let Some(name) = target {
        attrs.insert("target".into(), name.into());
    }
    attrs
}

trait CollectionApi {
    type Item: PartialEq;
    async fn search(&self, attrs: &Attributes) -> Result<Vec<Self::Item>>;
    async fn locked(&self, item: Option<&Self::Item>) -> Result<bool>;
    async fn attrs(&self, item: &Self::Item) -> Result<Attributes>;
    async fn bytes(&self, item: &Self::Item) -> Result<Zeroizing<Vec<u8>>>;
    async fn batch(&self, items: &[Self::Item]) -> Result<Vec<Zeroizing<Vec<u8>>>>;
    async fn set(&self, item: &Self::Item, record: &[u8]) -> Result<()>;
    async fn create(&self, attrs: &Attributes, record: &[u8]) -> Result<()>;
    async fn remove(&self, item: &Self::Item) -> Result<()>;
}

struct Connection {
    service: api::Service,
    collection: api::Collection,
    session: Arc<api::Session>,
    key: Arc<oo7::Key>,
    interaction: Interaction,
}
impl Connection {
    async fn open(interaction: Interaction) -> Result<Self> {
        let bus = zbus::connection::Builder::session()
            .map_err(|_| Error::Unavailable)?
            .method_timeout(Duration::from_secs(30))
            .build()
            .await
            .map_err(|_| Error::Unavailable)?;
        let service = api::Service::new(&bus)
            .await
            .map_err(|_| Error::Unavailable)?;
        let private = oo7::Key::generate_private_key().map_err(|_| Error::Unavailable)?;
        let public = oo7::Key::generate_public_key(&private).map_err(|_| Error::Unavailable)?;
        let (peer, session) = service
            .open_session(Some(public))
            .await
            .map_err(|_| Error::Unavailable)?;
        let peer = peer.ok_or(Error::Unavailable)?;
        let key = oo7::Key::generate_aes_key(&private, &peer).map_err(|_| Error::Unavailable)?;
        let collection = service
            .read_alias(Service::DEFAULT_COLLECTION)
            .await
            .map_err(|_| Error::Unavailable)?
            .ok_or(Error::Unavailable)?;
        Ok(Self {
            service,
            collection,
            session: Arc::new(session),
            key: Arc::new(key),
            interaction,
        })
    }
    fn encode(&self, record: &[u8]) -> Result<api::DBusSecret> {
        api::DBusSecret::new_encrypted(self.session.clone(), oo7::Secret::blob(record), &self.key)
            .map_err(|_| Error::Unavailable)
    }
    fn decode(&self, record: api::DBusSecret) -> Result<Zeroizing<Vec<u8>>> {
        let value = record
            .decrypt(Some(&self.key))
            .map_err(|_| Error::Damaged)?;
        if value.as_bytes().len() > MAX_SECRET_LEN + 12 {
            return Err(Error::Limit);
        }
        Ok(Zeroizing::new(value.as_bytes().to_vec()))
    }
    async fn prompt(&self, path: OwnedObjectPath) -> Result<Option<OwnedValue>> {
        let Some(prompt) = api::Prompt::new(self.service.inner().connection(), path)
            .await
            .map_err(|_| Error::Unavailable)?
        else {
            return Ok(None);
        };
        choose_prompt(
            self.interaction,
            async { prompt.dismiss().await.map_err(|_| Error::Unavailable) },
            async {
                prompt
                    .receive_completed(None)
                    .await
                    .map_err(|_| Error::Unavailable)
            },
        )
        .await
        .map(Some)
    }
}

async fn choose_prompt<T>(
    interaction: Interaction,
    dismiss: impl Future<Output = Result<()>>,
    show: impl Future<Output = Result<T>>,
) -> Result<T> {
    match interaction {
        Interaction::Silent => {
            let _ = dismiss.await;
            Err(Error::InteractionRequired)
        }
        Interaction::OwnerInitiated => show.await,
    }
}

impl CollectionApi for Connection {
    type Item = api::Item;
    async fn search(&self, attrs: &Attributes) -> Result<Vec<Self::Item>> {
        self.collection
            .search_items(attrs)
            .await
            .map_err(|_| Error::Unavailable)
    }
    async fn locked(&self, item: Option<&Self::Item>) -> Result<bool> {
        let proxy = match item {
            Some(item) => item.inner(),
            None => self.collection.inner(),
        };
        proxy
            .get_property("Locked")
            .await
            .map_err(|_| Error::Unavailable)
    }
    async fn attrs(&self, item: &Self::Item) -> Result<Attributes> {
        item.attributes().await.map_err(|_| Error::Unavailable)
    }
    async fn bytes(&self, item: &Self::Item) -> Result<Zeroizing<Vec<u8>>> {
        self.decode(
            item.secret(&self.session)
                .await
                .map_err(|_| Error::Unavailable)?,
        )
    }
    async fn batch(&self, items: &[Self::Item]) -> Result<Vec<Zeroizing<Vec<u8>>>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let mut found: BTreeMap<_, _> = self
            .service
            .secrets(items, &self.session)
            .await
            .map_err(|_| Error::Unavailable)?
            .into_iter()
            .map(|(item, value)| (item.inner().path().as_str().to_owned(), value))
            .collect();
        if found.len() != items.len() {
            return Err(Error::Unavailable);
        }
        items
            .iter()
            .map(|item| {
                self.decode(
                    found
                        .remove(item.inner().path().as_str())
                        .ok_or(Error::Unavailable)?,
                )
            })
            .collect()
    }
    async fn set(&self, item: &Self::Item, record: &[u8]) -> Result<()> {
        item.set_secret(&self.encode(record)?)
            .await
            .map_err(|_| Error::Unavailable)
    }
    async fn create(&self, attrs: &Attributes, record: &[u8]) -> Result<()> {
        let properties = api::Properties::for_item("Navak credential", attrs);
        let secret = self.encode(record)?;
        let (new, prompt): (OwnedObjectPath, OwnedObjectPath) = self
            .collection
            .inner()
            .call("CreateItem", &(properties, &secret, true))
            .await
            .map_err(|_| Error::Unavailable)?;
        let created = match self.prompt(prompt).await? {
            Some(value) => OwnedObjectPath::try_from(value).map_err(|_| Error::Unavailable)?,
            None => new,
        };
        if created.as_str() == "/" {
            return Err(Error::Unavailable);
        }
        Ok(())
    }
    async fn remove(&self, item: &Self::Item) -> Result<()> {
        let prompt: OwnedObjectPath = item
            .inner()
            .call("Delete", &())
            .await
            .map_err(|_| Error::Unavailable)?;
        self.prompt(prompt).await?;
        Ok(())
    }
}
struct Items<'a, C> {
    collection: &'a C,
    profile: &'a str,
}
impl<'a, C: CollectionApi> Items<'a, C> {
    fn new(collection: &'a C, profile: &'a str) -> Self {
        Self {
            collection,
            profile,
        }
    }
    async fn existing(&self, target: &str) -> Result<Option<C::Item>> {
        let mut items = self
            .collection
            .search(&attributes(self.profile, Some(target)))
            .await?;
        if items.len() > 1 {
            return Err(Error::Damaged);
        }
        let item = items.pop();
        if let Some(found) = item.as_ref() {
            let attrs = self.collection.attrs(found).await?;
            if attributes(self.profile, Some(target))
                .iter()
                .any(|(k, v)| attrs.get(k) != Some(v))
            {
                return Err(Error::Damaged);
            }
        }
        Ok(item)
    }
    async fn write(&self, target: &str, record: &[u8]) -> Result<()> {
        if self.collection.locked(None).await? {
            return Err(Error::Locked);
        }
        if let Some(item) = self.existing(target).await? {
            if self.collection.locked(Some(&item)).await? {
                return Err(Error::Locked);
            }
            return self.collection.set(&item, record).await;
        }
        self.collection
            .create(&attributes(self.profile, Some(target)), record)
            .await
    }
    async fn read(&self, target: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let Some(item) = self.existing(target).await? else {
            return Ok(None);
        };
        if self.collection.locked(Some(&item)).await? {
            return Err(Error::Locked);
        }
        self.collection.bytes(&item).await.map(Some)
    }
    async fn delete(&self, target: &str) -> Result<bool> {
        let Some(item) = self.existing(target).await? else {
            return Ok(false);
        };
        if self.collection.locked(Some(&item)).await? {
            return Err(Error::Locked);
        }
        self.collection.remove(&item).await?;
        Ok(true)
    }
    async fn selected(&self, prefix: &str) -> Result<BTreeMap<String, C::Item>> {
        let items = self
            .collection
            .search(&attributes(self.profile, None))
            .await?;
        if items.len() > crate::vault::MAX_ITEMS {
            return Err(Error::Limit);
        }
        let mut selected = BTreeMap::new();
        for item in items {
            let mut attrs = self.collection.attrs(&item).await?;
            if attrs.get("application").map(String::as_str) != Some(APP)
                || attrs.get("profile").map(String::as_str) != Some(self.profile)
            {
                return Err(Error::Damaged);
            }
            let name = attrs.remove("target").ok_or(Error::Damaged)?;
            crate::validate(&name).map_err(|_| Error::Damaged)?;
            if name.starts_with(prefix) && selected.insert(name, item).is_some() {
                return Err(Error::Damaged);
            }
        }
        Ok(selected)
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        Ok(self.selected(prefix).await?.into_keys().collect())
    }
    async fn records(&self, prefix: &str) -> Result<BTreeMap<String, Zeroizing<Vec<u8>>>> {
        if self.collection.locked(None).await? {
            return Err(Error::Locked);
        }
        let (names, items): (Vec<_>, Vec<_>) = self.selected(prefix).await?.into_iter().unzip();
        for item in &items {
            if self.collection.locked(Some(item)).await? {
                return Err(Error::Locked);
            }
        }
        let values = self.collection.batch(&items).await?;
        if values.len() != names.len() {
            return Err(Error::Unavailable);
        }
        if self.collection.locked(None).await? {
            return Err(Error::Locked);
        }
        let after = self.selected(prefix).await?;
        if after.len() != names.len()
            || names
                .iter()
                .zip(&items)
                .any(|(name, item)| after.get(name) != Some(item))
        {
            return Err(Error::Unavailable);
        }
        Ok(names.into_iter().zip(values).collect())
    }
}
pub(super) async fn write(
    scope: &str,
    mode: Interaction,
    target: &str,
    value: &[u8],
) -> Result<()> {
    let session = Connection::open(mode).await?;
    Items::new(&session, scope).write(target, value).await
}
pub(super) async fn read(scope: &str, target: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let session = Connection::open(Interaction::Silent).await?;
    Items::new(&session, scope).read(target).await
}
pub(super) async fn delete(scope: &str, mode: Interaction, target: &str) -> Result<bool> {
    let session = Connection::open(mode).await?;
    Items::new(&session, scope).delete(target).await
}
pub(super) async fn list(scope: &str, prefix: &str) -> Result<Vec<String>> {
    let session = Connection::open(Interaction::Silent).await?;
    Items::new(&session, scope).list(prefix).await
}
pub(super) async fn records(
    scope: &str,
    prefix: &str,
) -> Result<BTreeMap<String, Zeroizing<Vec<u8>>>> {
    let session = Connection::open(Interaction::Silent).await?;
    Items::new(&session, scope).records(prefix).await
}
#[cfg(test)]
mod tests;
