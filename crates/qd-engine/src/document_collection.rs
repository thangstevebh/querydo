//! Making and dropping a collection or a view. As with every write, the user reads the command
//! first, and what runs is that command. The server says little of either: it is asked before for
//! what is in the way or goes too, and after for what became of a command without an answer.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use qd_core::{
    CollectionId, CollectionKind, CollectionName, CollectionRefusal, CollectionSizes,
    CollectionUse, Error, IndexBuilding, Result, ViewsOn,
};
use qd_driver::DocumentWriter;

use crate::document_edit::{DocumentsReadOnly, Saving};
use crate::document_index::{ended, to_the_end, while_awaited};
use crate::documents::{DocumentsHandle, closed};

/// A collection that the user wants to make, or to drop.
#[derive(Debug, Clone)]
pub struct AskedCollection {
    pub name: CollectionName,
    /// What the messages call the server: the name of its connection.
    pub server: String,
}

/// A collection to be made, for the user to read before it.
#[derive(Debug)]
pub struct CollectionPlan {
    asked: AskedCollection,
    command: String,
    started: AtomicBool,
}

impl CollectionPlan {
    pub fn collection(&self) -> &CollectionName {
        &self.asked.name
    }

    /// As it is typed in the database's shell.
    pub fn command(&self) -> &str {
        &self.command
    }
}

/// The server has the new collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionMade {
    pub name: CollectionName,
    /// No answer came, and the server had it when it was asked again.
    pub after_a_loss: bool,
}

impl CollectionMade {
    pub fn told(&self) -> String {
        let name = &self.name;
        match self.after_a_loss {
            false => format!("Created {name}."),
            true => format!("The connection was lost. The server has {name} now."),
        }
    }
}

/// Why no collection was made, or not for certain.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CollectionError {
    #[error("Can't create a collection: {}.", .0.reason())]
    ReadOnly(DocumentsReadOnly),
    /// Of the name. A sentence.
    #[error("{0}")]
    Problem(String),
    #[error(
        "{} already has a {} named {}.",
        .name.database,
        if *.view { "view" } else { "collection" },
        .name.collection
    )]
    Taken { name: CollectionName, view: bool },
    #[error("This plan has run already. Review the collection again.")]
    AlreadyRun,
    #[error("The collection was not created: {}", refused(.refusal, .name, "create"))]
    Refused {
        name: CollectionName,
        refusal: CollectionRefusal,
    },
    #[error("The connection was lost. {0} was not created.")]
    Lost(CollectionName),
    #[error(
        "The connection was lost, and {server} does not answer. It is not known whether {name} \
         was created."
    )]
    NotKnown {
        name: CollectionName,
        server: String,
    },
    #[error("The collection was not created: {}", ended(.0))]
    Query(Error),
}

/// A collection or a view to be dropped, for the user to read before it: what goes with it, and
/// what stays without it.
#[derive(Debug)]
pub struct CollectionDropPlan {
    asked: AskedCollection,
    command: String,
    there: CollectionUse,
    sizes: Option<CollectionSizes>,
    building: Vec<IndexBuilding>,
    started: AtomicBool,
}

impl CollectionDropPlan {
    pub fn collection(&self) -> &CollectionName {
        &self.asked.name
    }

    /// As it is typed in the database's shell.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// Dropping it drops no document.
    pub fn is_view(&self) -> bool {
        matches!(self.kind(), CollectionKind::View { .. })
    }

    pub fn kind(&self) -> &CollectionKind {
        &self.there.found.collection.kind
    }

    /// How many documents and indexes go, and how large they are. `None` for a view, and when this
    /// user may not see it.
    pub fn sizes(&self) -> Option<&CollectionSizes> {
        self.sizes.as_ref()
    }

    /// The view reads a collection that is not there any more.
    pub fn is_on_nothing(&self) -> bool {
        self.there.on_nothing
    }

    /// The views that read it, which stay. `None` when this user may not see what they read.
    pub fn views(&self) -> Option<&ViewsOn> {
        self.there.views.as_ref()
    }

    /// The indexes that the server was making of it, as far as this user may see them. They come to
    /// nothing with it.
    pub fn building(&self) -> &[IndexBuilding] {
        &self.building
    }

    /// The database has nothing else, and is gone too.
    pub fn takes_the_database(&self) -> bool {
        self.there.last
    }

    /// The name that the user must type before the run, on every connection: that of the
    /// collection. None for a view, which has no documents of its own.
    pub fn name_to_type(&self) -> Option<&str> {
        (!self.is_view()).then_some(self.asked.name.collection.as_str())
    }
}

/// A collection or a view that is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionDropped {
    pub name: CollectionName,
    /// No answer came, and it was gone when the server was asked again.
    pub after_a_loss: bool,
}

impl CollectionDropped {
    pub fn told(&self) -> String {
        let name = &self.name;
        match self.after_a_loss {
            false => format!("Dropped {name}."),
            true => format!("The connection was lost. The server has dropped {name} by now."),
        }
    }
}

/// Why nothing was dropped, or not for certain.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CollectionDropError {
    #[error("Can't drop a collection: {}.", .0.reason())]
    ReadOnly(DocumentsReadOnly),
    /// The database needs this one. A sentence.
    #[error("{0}")]
    Never(String),
    #[error("The collection was not dropped: type {0} to go on.")]
    NameNotTyped(String),
    #[error("This plan has run already. Review the collection again.")]
    AlreadyRun,
    #[error("{0} is gone already. Nothing was dropped.")]
    Gone(CollectionName),
    /// Another one has its name by now.
    #[error("{0} is not as you reviewed it: someone replaced it. Nothing was dropped.")]
    Replaced(CollectionName),
    #[error("{name} was not dropped: {}", refused(.refusal, .name, "drop"))]
    Refused {
        name: CollectionName,
        refusal: CollectionRefusal,
    },
    #[error("The connection was lost. {0} was not dropped.")]
    Lost(CollectionName),
    #[error(
        "The connection was lost, and {server} does not answer. It is not known whether {name} \
         was dropped."
    )]
    NotKnown {
        name: CollectionName,
        server: String,
    },
    #[error("Nothing was dropped: {}", ended(.0))]
    Query(Error),
}

/// `verb`: what the user may not do.
fn refused(refusal: &CollectionRefusal, name: &CollectionName, verb: &str) -> String {
    match refusal {
        CollectionRefusal::Replaced => "someone dropped or replaced it.".into(),
        CollectionRefusal::Taken => "its name is taken by now.".into(),
        CollectionRefusal::Busy => "another program is using it. Try again later.".into(),
        CollectionRefusal::NotAllowed => {
            let database = &name.database;
            format!("this user may not {verb} collections of {database} on this server.")
        }
        CollectionRefusal::Other(said) => format!("{said}."),
    }
}

impl DocumentsHandle {
    /// The command that makes a collection. Nothing is sent.
    pub fn prepare_collection(
        &self,
        asked: AskedCollection,
    ) -> Result<Arc<CollectionPlan>, CollectionError> {
        self.may_write().map_err(CollectionError::ReadOnly)?;
        let command = self.saving().driver().collection_command(&asked.name);
        Ok(Arc::new(CollectionPlan {
            command: command.map_err(CollectionError::Problem)?,
            asked,
            started: AtomicBool::new(false),
        }))
    }

    /// Makes the collection of `plan`, once, unless its name is taken: the server would not say so.
    pub fn create_collection(
        &self,
        plan: &Arc<CollectionPlan>,
    ) -> impl Future<Output = Result<CollectionMade, CollectionError>> + Send + 'static + use<>
    {
        let started = match self.may_write() {
            Err(why) => Err(CollectionError::ReadOnly(why)),
            Ok(()) if plan.started.swap(true, Ordering::SeqCst) => Err(CollectionError::AlreadyRun),
            Ok(()) => Ok(()),
        };
        let (handle, plan) = (self.clone(), Arc::clone(plan));
        async move {
            started?;
            let made = to_the_end(async move { create(handle.saving(), &plan.asked).await });
            made.await.unwrap_or(Err(CollectionError::Query(closed())))
        }
    }

    /// Looks at what a drop takes with it. It writes nothing, and ends when nobody waits for the
    /// plan any more.
    pub fn prepare_drop_collection(
        &self,
        asked: AskedCollection,
    ) -> impl Future<Output = Result<Arc<CollectionDropPlan>, CollectionDropError>>
    + Send
    + 'static
    + use<> {
        let plan = while_awaited(review(self.clone(), asked));
        async move {
            let plan = plan.await;
            plan.unwrap_or_else(|_| Err(CollectionDropError::Query(closed())))
                .map(Arc::new)
        }
    }

    /// Drops the collection or the view of `plan`, once. `typed` is what the user typed for
    /// [`CollectionDropPlan::name_to_type`]; without the right name nothing is sent.
    pub fn drop_collection(
        &self,
        plan: &Arc<CollectionDropPlan>,
        typed: Option<&str>,
    ) -> impl Future<Output = Result<CollectionDropped, CollectionDropError>> + Send + 'static + use<>
    {
        let may = self.may_drop_collection(plan, typed);
        let (handle, plan) = (self.clone(), Arc::clone(plan));
        async move {
            may?;
            let dropped = to_the_end(async move { drop_reviewed(handle.saving(), &plan).await });
            dropped
                .await
                .unwrap_or(Err(CollectionDropError::Query(closed())))
        }
    }

    fn may_drop_collection(
        &self,
        plan: &CollectionDropPlan,
        typed: Option<&str>,
    ) -> Result<(), CollectionDropError> {
        self.may_write().map_err(CollectionDropError::ReadOnly)?;
        if let Some(name) = plan.name_to_type()
            && typed != Some(name)
        {
            return Err(CollectionDropError::NameNotTyped(name.to_owned()));
        }
        match plan.started.swap(true, Ordering::SeqCst) {
            true => Err(CollectionDropError::AlreadyRun),
            false => Ok(()),
        }
    }
}

async fn create(
    saving: &Saving,
    asked: &AskedCollection,
) -> Result<CollectionMade, CollectionError> {
    let query = |error| CollectionError::Query(saving.through_tunnel(error));
    let name = &asked.name;
    let mut writer = saving.writer().map_err(CollectionError::Query)?;
    writer.connect().await.map_err(query)?;
    if let Some(there) = writer.found(name).await.map_err(query)? {
        writer.rest().await;
        return Err(CollectionError::Taken {
            name: name.clone(),
            view: matches!(there.collection.kind, CollectionKind::View { .. }),
        });
    }
    let made = |after_a_loss| CollectionMade {
        name: name.clone(),
        after_a_loss,
    };
    let end = match writer.create_collection(name).await {
        Ok(Ok(())) => Ok(made(false)),
        // The time can be up when it was just made.
        Ok(Err(CollectionRefusal::Busy)) if matches!(writer.found(name).await, Ok(Some(_))) => {
            Ok(made(false))
        }
        Ok(Err(refusal)) => Err(CollectionError::Refused {
            name: name.clone(),
            refusal,
        }),
        Err(Error::ConnectionLost { .. }) => match after_a_loss(&mut *writer, name).await {
            Ok(Some(_)) => Ok(made(true)),
            Ok(None) => Err(CollectionError::Lost(name.clone())),
            Err(_) => Err(CollectionError::NotKnown {
                name: name.clone(),
                server: asked.server.clone(),
            }),
        },
        Err(error) => Err(query(error)),
    };
    writer.rest().await;
    end
}

async fn review(
    handle: DocumentsHandle,
    asked: AskedCollection,
) -> Result<CollectionDropPlan, CollectionDropError> {
    handle.may_write().map_err(CollectionDropError::ReadOnly)?;
    let command = handle.saving().driver().collection_drop(&asked.name);
    let command = command.map_err(CollectionDropError::Never)?;
    let query = CollectionDropError::Query;
    let there = handle.uses(&asked.name).await.map_err(query)?;
    let there = there.ok_or_else(|| CollectionDropError::Gone(asked.name.clone()))?;
    let (sizes, building) = match there.found.collection.kind {
        CollectionKind::TimeSeries => {
            let name = asked.name.collection.clone();
            let why = DocumentsReadOnly::TimeSeries(name);
            return Err(CollectionDropError::ReadOnly(why));
        }
        CollectionKind::View { .. } => (None, Vec::new()),
        CollectionKind::Collection => {
            let sizes = shown(handle.sizes(&asked.name).await).map_err(query)?;
            let building = shown(handle.building(&asked.name).await).map_err(query)?;
            (sizes, building.unwrap_or_default())
        }
    };
    Ok(CollectionDropPlan {
        asked,
        command,
        there,
        sizes,
        building,
        started: AtomicBool::new(false),
    })
}

/// `None` when the server does not show it to this user, who may drop the collection all the same.
fn shown<T>(answer: Result<T>) -> Result<Option<T>> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(Error::Database(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn drop_reviewed(
    saving: &Saving,
    plan: &CollectionDropPlan,
) -> Result<CollectionDropped, CollectionDropError> {
    let query = |error| CollectionDropError::Query(saving.through_tunnel(error));
    let (name, reviewed) = (&plan.asked.name, &plan.there.found);
    let mut writer = saving.writer().map_err(CollectionDropError::Query)?;
    writer.connect().await.map_err(query)?;
    let now = writer.found(name).await.map_err(query)?;
    let now = now.ok_or_else(|| CollectionDropError::Gone(name.clone()))?;
    if !reviewed.is_still(&now) {
        return Err(CollectionDropError::Replaced(name.clone()));
    }
    let dropped = |after_a_loss| CollectionDropped {
        name: name.clone(),
        after_a_loss,
    };
    let id = CollectionId(reviewed.id.0.or(now.id.0));
    let end = match writer.drop_collection(name, id).await {
        Ok(Ok(())) => Ok(dropped(false)),
        // The time can be up when it was just dropped.
        Ok(Err(CollectionRefusal::Busy)) if matches!(writer.found(name).await, Ok(None)) => {
            Ok(dropped(false))
        }
        Ok(Err(refusal)) => Err(CollectionDropError::Refused {
            name: name.clone(),
            refusal,
        }),
        Err(Error::ConnectionLost { .. }) => match after_a_loss(&mut *writer, name).await {
            Ok(Some(now)) if reviewed.is_still(&now) => {
                Err(CollectionDropError::Lost(name.clone()))
            }
            // Another one by now is no longer the one that was to go.
            Ok(_) => Ok(dropped(true)),
            Err(_) => Err(CollectionDropError::NotKnown {
                name: name.clone(),
                server: plan.asked.server.clone(),
            }),
        },
        Err(error) => Err(query(error)),
    };
    writer.rest().await;
    end
}

/// What has the name once nothing sent before is still to be done.
async fn after_a_loss(
    writer: &mut dyn DocumentWriter,
    name: &CollectionName,
) -> Result<Option<qd_core::CollectionFound>> {
    writer.settle().await?;
    writer.found(name).await
}
