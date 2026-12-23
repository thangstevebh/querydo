//! `qd points`: reads a collection of a database that takes no SQL, through the engine's
//! `PointsHandle`.

use std::io::{self, BufWriter, IsTerminal, Write};

use qd_core::{CollectionInfo, Error, PointFilter, PointOrder, PointQuery, Similar};
use qd_engine::{Engine, ExportError, Outcome, PointsHandle, RunState};

use crate::cli::{Format, MOST_SIMILAR, PointsArgs, SIMILAR, pick_format};
use crate::connect::{self, Target};
use crate::exit::{Exit, Failure, fail};
use crate::output::{End, Output, write_failed};
use crate::report;
use crate::signals::Signals;
use crate::ssh;
use crate::table::write_table;

pub async fn run(args: PointsArgs) -> Exit {
    let path = args.output.as_deref();
    let format = pick_format(args.format, path, io::stdout().is_terminal());
    if let Err(error) = args.check(format) {
        error.exit();
    }
    let output = match Output::ask_and_open(path, &args.rows, args.yes, "nothing was read").await {
        Ok(Some(output)) => output,
        Ok(None) => return Exit::Failed,
        Err(failure) => return fail(failure),
    };
    let end = match read(&args, format, &output).await {
        Ok(end) => end,
        Err(failure) => End::stop(fail(failure)),
    };
    output.end(end, path, args.quiet)
}

async fn read(args: &PointsArgs, format: Format, output: &Output) -> Result<End, Failure> {
    let ssh = ssh::route(&args.ssh)?;
    let target = Target::new(args.conn.as_deref(), args.url.as_deref(), ssh.as_ref())?;
    let kind = connect::database_of(target, |_| {})?;
    if kind.sql().is_some() {
        return Err(Failure::new(
            Exit::Usage,
            format!(
                "{} has tables, not collections of points; read one with `qd -e SQL`",
                kind.products().join(" or ")
            ),
        ));
    }
    let warn = |message: &str| eprintln!("warning: {message}");
    let mut prepared = connect::prepare(target, &warn).await?;
    let engine = connect::engine();
    let points = connect::connect_points(&engine, &mut prepared).await?;
    let signals = Signals::listen(points.clone(), output.temp_files()).map_err(|error| {
        Failure::new(Exit::Failed, format!("cannot listen for Ctrl+C: {error}"))
    })?;
    let reader = Reader {
        args,
        format,
        output,
        engine: &engine,
        points: &points,
        signals: &signals,
    };
    let end = reader.run().await;
    let _ = points.close().await;
    match (end, signals.received()) {
        (Ok(end), _) if end.exit == Exit::BrokenPipe => Ok(end),
        (_, Some(exit)) => {
            eprintln!("cancelled");
            Ok(End::stop(exit))
        }
        (end, None) => end,
    }
}

struct Reader<'a> {
    args: &'a PointsArgs,
    format: Format,
    output: &'a Output,
    engine: &'a Engine,
    points: &'a PointsHandle,
    signals: &'a Signals,
}

impl Reader<'_> {
    async fn run(&self) -> Result<End, Failure> {
        let info = self.points.collection(&self.args.collection);
        let info = self.signals.until_done(info).await.map_err(failed)?;
        let query = query(self.args, &info)?;
        let mut left_out = 0;
        if query.order.is_some() && self.signals.received().is_none() {
            let count = self.points.left_out(info.clone(), query.clone());
            left_out = self.signals.until_done(count).await.map_err(failed)?;
        }
        if self.signals.received().is_some() {
            return Ok(End::stop(Exit::Interrupted));
        }
        let end = match self.format {
            Format::Table => self.table(info, query).await?,
            _ => self.export(info, query).await?,
        };
        if end.keep
            && left_out > 0
            && let Some(key) = &self.args.sort
        {
            eprintln!("warning: {}", left_out_line(left_out, key));
        }
        Ok(end)
    }

    async fn export(&self, info: CollectionInfo, query: PointQuery) -> Result<End, Failure> {
        let format = self.args.rows.format(self.format);
        let sink = match self.output.sink(format.expect("a table is not exported")) {
            Ok(sink) => sink,
            Err(error) => return Ok(write_failed(&error)),
        };
        let export = self.points.export(info, query, sink);
        match self.signals.until_done(export).await {
            Ok(summary) => {
                self.status(summary.rows, summary.elapsed);
                Ok(done())
            }
            Err(ExportError::Write(error)) => Ok(write_failed(&error)),
            Err(ExportError::Query(error)) => Err(failed(error)),
        }
    }

    /// Read to the end, or to a memory cap, before the first line is laid out, as `qd` lays out
    /// the rows of a statement.
    async fn table(&self, info: CollectionInfo, query: PointQuery) -> Result<End, Failure> {
        let mut run = self.points.read(info, query);
        run.load_all();
        let status = self.signals.until_done(run.finished()).await;
        if let RunState::Failed(error) = status.state {
            return Err(failed(error));
        }
        // Closed or cancelled under way: a table of a part would pass for the whole.
        let whole = matches!(status.state, RunState::Done | RunState::CapReached(_));
        let Some(Outcome::Rows { columns }) = status.outcome.as_ref().filter(|_| whole) else {
            return Err(failed(Error::Cancelled));
        };
        let mut out = BufWriter::with_capacity(64 << 10, self.output.writer());
        let rows = run.buffer().rows(0..status.loaded);
        let null = self.args.rows.null.as_deref().unwrap_or("NULL");
        let stopped = || self.signals.received().is_some();
        let written = write_table(&mut out, columns, || rows.iter(), null, stopped)
            .and_then(|whole| out.flush().map(|()| whole));
        match written {
            Ok(true) => {}
            Ok(false) => return Ok(End::stop(Exit::Interrupted)),
            Err(error) => return Ok(write_failed(&error)),
        }
        self.status(status.loaded as u64, status.elapsed);
        if let RunState::CapReached(cap) = status.state {
            let settings = self.engine.settings();
            let line = report::cap_line(cap, settings, status.loaded, "point");
            eprintln!("{line}");
            return Ok(End::stop(Exit::Failed));
        }
        Ok(done())
    }

    fn status(&self, points: u64, elapsed: std::time::Duration) {
        if !self.args.quiet {
            eprintln!("{}", report::points_line(points, elapsed));
        }
    }
}

fn done() -> End {
    End {
        exit: Exit::Done,
        keep: true,
    }
}

/// The flags as the collection takes them; what it cannot do is said before the read.
fn query(args: &PointsArgs, info: &CollectionInfo) -> Result<PointQuery, Failure> {
    if let Some(key) = &args.sort {
        check_sorts(info, key)?;
    }
    let similar = match &args.like {
        Some(to) => Some(Similar {
            to: to.clone(),
            vector: vector(info, args.vector.as_deref())?,
            limit: similar_limit(args, info)?,
            exact: args.exact,
        }),
        None => None,
    };
    Ok(PointQuery {
        filter: args.filter.clone().map(PointFilter::Json),
        order: args.sort.clone().map(|key| PointOrder {
            key,
            descending: args.desc,
        }),
        // Of the points nearest, not of the collection.
        limit: match similar {
            Some(_) => None,
            None => args.limit.map(std::num::NonZeroU64::get),
        },
        similar,
        with_vectors: args.vectors,
    })
}

fn check_sorts(info: &CollectionInfo, key: &str) -> Result<(), Failure> {
    if info.index(key).is_some_and(|index| index.kind.sorts()) {
        return Ok(());
    }
    let sorts: Vec<&str> = info
        .indexes
        .iter()
        .filter(|index| index.kind.sorts())
        .map(|index| index.key.as_str())
        .collect();
    let hint = if sorts.is_empty() {
        format!("`{}` has no such index", info.name)
    } else {
        format!("`{}` sorts by {}", info.name, sorts.join(", "))
    };
    Err(Failure::new(
        Exit::Usage,
        format!(
            "cannot sort by `{key}`: it takes an integer, float or datetime index\nhint: {hint}"
        ),
    ))
}

/// The vector `--like` compares. A collection's vector without a name is the server's own
/// default; without one, a collection with several wants a choice.
fn vector(info: &CollectionInfo, asked: Option<&str>) -> Result<Option<String>, Failure> {
    let named: Vec<&str> = info
        .vectors
        .iter()
        .filter_map(|vector| vector.name.as_deref())
        .collect();
    let refuse = |message: String| Err(Failure::new(Exit::Usage, message));
    let collection = &info.name;
    match asked {
        Some(name) if named.contains(&name) => Ok(Some(name.to_owned())),
        Some(name) if named.is_empty() => refuse(format!(
            "`{collection}` has no vector `{name}`; its vector has no name, so leave out --vector"
        )),
        Some(name) => refuse(format!(
            "`{collection}` has no vector `{name}`; it has {}",
            named.join(", ")
        )),
        None if info.vectors.is_empty() => refuse(format!(
            "`{collection}` has no vectors, so no point is similar to another"
        )),
        None if named.len() < info.vectors.len() => Ok(None),
        None if named.len() == 1 => Ok(Some(named[0].to_owned())),
        None => refuse(format!(
            "`{collection}` has several vectors; choose one with --vector: {}",
            named.join(", ")
        )),
    }
}

/// Fewer when the collection answers with fewer.
fn similar_limit(args: &PointsArgs, info: &CollectionInfo) -> Result<usize, Failure> {
    let most = info
        .max_limit
        .map_or(MOST_SIMILAR, |most| MOST_SIMILAR.min(most as u64));
    match args.limit {
        Some(asked) if asked.get() > most => Err(Failure::new(
            Exit::Usage,
            format!(
                "`{}` gives at most {most} similar points, and --limit asks for {asked}",
                info.name
            ),
        )),
        Some(asked) => Ok(asked.get() as usize),
        None => Ok(SIMILAR.min(most) as usize),
    }
}

/// `110 points have no value to sort by in `price` and are left out`
fn left_out_line(points: u64, key: &str) -> String {
    let (have, are) = if points == 1 {
        ("has", "is")
    } else {
        ("have", "are")
    };
    format!(
        "{} {have} no value to sort by in `{key}` and {are} left out",
        report::counted(points, "point")
    )
}

/// The connection is opened again when the server closed it, so it can fail to open here too.
pub fn failed(error: Error) -> Failure {
    let exit = match error {
        Error::ConnectionLost { .. } | Error::Connect { .. } | Error::Tls { .. } => Exit::Connect,
        Error::FilterJson(_) => Exit::Usage,
        _ => Exit::Failed,
    };
    Failure::new(exit, error.to_string())
}

#[cfg(test)]
mod tests {
    use qd_core::{IndexKind, PayloadIndex, PointId, VectorInfo};

    use super::*;

    fn info(vectors: &[Option<&str>], indexes: &[(&str, IndexKind)]) -> CollectionInfo {
        CollectionInfo {
            name: "products".to_owned(),
            points: Some(200),
            status: None,
            created: None,
            vectors: vectors
                .iter()
                .map(|name| VectorInfo {
                    name: name.map(str::to_owned),
                    size: Some(4),
                    distance: Some("Cosine".to_owned()),
                    multi: false,
                    sparse: false,
                })
                .collect(),
            indexes: indexes
                .iter()
                .map(|(key, kind)| PayloadIndex {
                    key: (*key).to_owned(),
                    kind: kind.clone(),
                    points: None,
                })
                .collect(),
            max_limit: None,
            json: "{}".to_owned(),
        }
    }

    fn args(flags: &[&str]) -> PointsArgs {
        use clap::Parser;

        use crate::cli::{Cli, Command};

        let mut all = vec!["qd", "points", "products", "--conn", "vectors"];
        all.extend_from_slice(flags);
        match Cli::try_parse_from(all).unwrap().command {
            Some(Command::Points(args)) => args,
            other => panic!("{other:?}"),
        }
    }

    fn refusal<T: std::fmt::Debug>(result: Result<T, Failure>) -> String {
        let failure = result.unwrap_err();
        assert_eq!(failure.exit, Exit::Usage, "{}", failure.message);
        failure.message
    }

    #[test]
    fn the_vector_to_compare() {
        let one = info(&[None], &[]);
        assert_eq!(vector(&one, None).unwrap(), None);
        assert_eq!(
            refusal(vector(&one, Some("image"))),
            "`products` has no vector `image`; its vector has no name, so leave out --vector"
        );
        let named = info(&[Some("image")], &[]);
        assert_eq!(vector(&named, None).unwrap().as_deref(), Some("image"));
        let several = info(&[Some("image"), Some("title")], &[]);
        assert_eq!(
            vector(&several, Some("title")).unwrap().as_deref(),
            Some("title")
        );
        assert_eq!(
            refusal(vector(&several, None)),
            "`products` has several vectors; choose one with --vector: image, title"
        );
        assert_eq!(
            refusal(vector(&several, Some("text"))),
            "`products` has no vector `text`; it has image, title"
        );
        let unnamed_first = info(&[None, Some("words")], &[]);
        assert_eq!(vector(&unnamed_first, None).unwrap(), None);
        assert_eq!(
            vector(&unnamed_first, Some("words")).unwrap().as_deref(),
            Some("words")
        );
        assert_eq!(
            refusal(vector(&info(&[], &[]), None)),
            "`products` has no vectors, so no point is similar to another"
        );
    }

    #[test]
    fn how_many_similar_points() {
        let mut info = info(&[None], &[]);
        let limit = |flags: &[&str], info: &CollectionInfo| similar_limit(&args(flags), info);
        assert_eq!(limit(&["--like", "1"], &info).unwrap(), 20);
        assert_eq!(
            limit(&["--like", "1", "--limit", "1000"], &info).unwrap(),
            1_000
        );
        info.max_limit = Some(15);
        assert_eq!(limit(&["--like", "1"], &info).unwrap(), 15);
        assert_eq!(
            refusal(limit(&["--like", "1", "--limit", "16"], &info)),
            "`products` gives at most 15 similar points, and --limit asks for 16"
        );
    }

    #[test]
    fn a_key_to_sort_by_needs_an_index_of_numbers_or_times() {
        let info = info(
            &[None],
            &[
                ("price", IndexKind::Float),
                ("name", IndexKind::Keyword),
                ("made.at", IndexKind::Datetime),
            ],
        );
        check_sorts(&info, "price").unwrap();
        check_sorts(&info, "made.at").unwrap();
        for key in ["name", "nope"] {
            assert_eq!(
                refusal(check_sorts(&info, key)),
                format!(
                    "cannot sort by `{key}`: it takes an integer, float or datetime index\n\
                     hint: `products` sorts by price, made.at"
                )
            );
        }
        let none = self::info(&[None], &[("name", IndexKind::Text)]);
        assert!(refusal(check_sorts(&none, "name")).ends_with("`products` has no such index"));
    }

    #[test]
    fn the_flags_make_the_query() {
        let info = info(&[None], &[("price", IndexKind::Float)]);
        let sorted = query(
            &args(&["--sort", "price", "--desc", "--limit", "5", "--vectors"]),
            &info,
        )
        .unwrap();
        assert_eq!(
            sorted,
            PointQuery {
                order: Some(PointOrder {
                    key: "price".to_owned(),
                    descending: true
                }),
                limit: Some(5),
                with_vectors: true,
                ..PointQuery::default()
            }
        );
        let similar = query(
            &args(&["--like", "7", "--limit", "5", "--exact", "--filter", "{}"]),
            &info,
        )
        .unwrap();
        assert_eq!(
            similar,
            PointQuery {
                filter: Some(PointFilter::Json("{}".to_owned())),
                similar: Some(Similar {
                    to: PointId::Number(7),
                    vector: None,
                    limit: 5,
                    exact: true
                }),
                ..PointQuery::default()
            }
        );
        assert_eq!(query(&args(&[]), &info).unwrap(), PointQuery::default());
    }

    #[test]
    fn what_sorting_leaves_out() {
        assert_eq!(
            left_out_line(1, "price"),
            "1 point has no value to sort by in `price` and is left out"
        );
        assert_eq!(
            left_out_line(110, "price"),
            "110 points have no value to sort by in `price` and are left out"
        );
    }
}
