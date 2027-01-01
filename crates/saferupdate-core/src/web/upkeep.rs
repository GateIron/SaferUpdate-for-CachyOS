// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the account that maintains a package in the AUR has done with it, from
//! GitHub's mirror of the AUR.
//!
//! A commit's dates, name and email address are whatever its author typed, and
//! the AUR publishes no record of who pushed it. Two things cannot be made up:
//! when the mirror received each push, and which account first submitted a
//! package. A commit is taken as the maintainer's when its address is the one on
//! the first commit of a package that account submitted before probation would
//! have begun.
//!
//! That shows who one who took a package over is not: even with an account
//! renamed to match, they submitted no such package. It does not show who
//! pushed a commit: another who could push may have signed with the
//! maintainer's address and handed the package back, or left. Whoever asks has
//! to have watched who maintains it since before the push.

use super::{
    Failure, GITHUB_API, GITHUB_HEADERS, Http, LONGEST_LIMIT, PAGE_TIMEOUT, UNNAMED_LIMIT, now,
    parse_aur_answer, percent_encode,
};
use crate::rules::Rules;
use crate::sources::{AurPackage, Upkeep};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};

/// The most of an account's other packages read for its address.
const MOST_OTHERS: usize = 3;

/// The most requests to GitHub one package takes: its pushes, its commits and
/// those of the others.
const MOST_FOR_ONE: usize = 2 + MOST_OTHERS;

/// The most requests to GitHub in an hour. Two computers behind one address
/// share the 60 it allows, and the kernel tracker needs some.
const MOST_AN_HOUR: usize = 20;

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;

/// Reads what maintainers have done, and keeps it between runs.
pub(super) struct Mirror {
    places: Places,
    http: Http,
    kept: Option<PathBuf>,
    record: Option<Record>,
}

struct Places {
    /// The mirror, in GitHub's API.
    mirror: String,
    /// The AUR's RPC interface.
    rpc: String,
}

impl Mirror {
    pub(super) fn new(rules: &Rules) -> Self {
        Self {
            places: Places {
                mirror: format!("{GITHUB_API}repos/{}", rules.aur_mirror()),
                rpc: rules.aur_rpc_url().to_owned(),
            },
            http: Http {
                timeout: PAGE_TIMEOUT,
                ..Http::default()
            },
            kept: None,
            record: None,
        }
    }

    pub(super) fn keep_in(&mut self, dir: &Path) {
        self.kept = Some(dir.join("aur-upkeep.json"));
    }

    pub(super) fn upkeep(&mut self, package: &AurPackage, settled: i64) -> Upkeep {
        let Self {
            places,
            http,
            kept,
            record,
        } = self;
        let record =
            record.get_or_insert_with(|| kept.as_deref().map(Record::load).unwrap_or_default());
        let upkeep = record.upkeep(places, package, settled, now(), &mut |url| {
            let headers: &[&str] = if url.starts_with(GITHUB_API) {
                &GITHUB_HEADERS
            } else {
                &[]
            };
            http.get(url, headers).map(|response| response.body)
        });
        if let Some(path) = kept {
            // Losing the record costs only asking again.
            let _ = record.save(path);
        }
        upkeep
    }
}

/// What was found of each package, kept between runs.
#[derive(Default, Serialize, Deserialize)]
struct Record {
    by_base: BTreeMap<String, Answer>,
    /// When GitHub was asked in the last hour, in seconds since the Unix
    /// epoch, once for each request.
    asked: Vec<i64>,
    /// When to ask again after no answer, in seconds since the Unix epoch.
    quiet_until: Option<i64>,
}

/// What was found of a package, which stands until it is pushed to or changes
/// hands.
#[derive(Serialize, Deserialize)]
struct Answer {
    maintainer: Option<String>,
    last_modified: i64,
    upkeep: Upkeep,
    /// When to ask again, in seconds since the Unix epoch, if time alone may
    /// change it.
    again: Option<i64>,
}

impl Record {
    fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec(self).map_err(io::Error::other)?;
        crate::atomic::write(path, &json, 0o644)
    }

    /// What the maintainer of `package` has done with it, as kept or else as
    /// `ask` gives what is at an address; nothing when that cannot be told.
    fn upkeep(
        &mut self,
        places: &Places,
        package: &AurPackage,
        settled: i64,
        now: i64,
        ask: &mut dyn FnMut(&str) -> Result<Vec<u8>, Failure>,
    ) -> Upkeep {
        let Some(account) = &package.maintainer else {
            return Upkeep::default();
        };
        let kept = self.by_base.get(&package.package_base).filter(|answer| {
            answer.maintainer == package.maintainer
                && answer.last_modified == package.last_modified
                && answer.again.is_none_or(|again| now < again)
        });
        if let Some(answer) = kept {
            return answer.upkeep;
        }
        self.asked.retain(|at| (now - HOUR..=now).contains(at));
        // A clock set back must not keep GitHub unasked for longer.
        let quiet = self
            .quiet_until
            .is_some_and(|until| (now + 1..=now + LONGEST_LIMIT).contains(&until));
        if quiet || self.asked.len() + MOST_FOR_ONE > MOST_AN_HOUR {
            return Upkeep::default();
        }
        let asked = &mut self.asked;
        let found = read(places, package, account, settled, &mut |url| {
            if url.starts_with(GITHUB_API) {
                asked.push(now);
            }
            ask(url)
        });
        let (upkeep, again) = match found {
            Ok(Some(upkeep)) if upkeep.alone_since.is_some() => (upkeep, None),
            Ok(Some(upkeep)) => (upkeep, Some(now + 7 * DAY)),
            Ok(None) | Err(Failure::NotFound) => (Upkeep::default(), Some(now + DAY)),
            Err(Failure::Limited { until }) => {
                self.quiet_until = Some(until);
                return Upkeep::default();
            }
            Err(Failure::Unavailable(_)) => {
                self.quiet_until = Some(now + UNNAMED_LIMIT);
                return Upkeep::default();
            }
        };
        self.by_base.insert(
            package.package_base.clone(),
            Answer {
                maintainer: package.maintainer.clone(),
                last_modified: package.last_modified,
                upkeep,
                again,
            },
        );
        upkeep
    }
}

/// What `account` has done with `package`, which it maintains: nothing when
/// its last commit is not known to be that account's, and none when the mirror
/// does not have its last push.
fn read(
    places: &Places,
    package: &AurPackage,
    account: &str,
    settled: i64,
    ask: &mut dyn FnMut(&str) -> Result<Vec<u8>, Failure>,
) -> Result<Option<Upkeep>, Failure> {
    let base = &package.package_base;
    let pushes = places.pushes(base, ask)?;
    let Some(last) = pushes
        .first()
        .filter(|last| last.at >= package.last_modified)
    else {
        return Ok(None);
    };
    let commits = places.commits(base, ask)?;
    let line = Line::back_from(&last.commit, &commits);
    let Some(email) = line.commits.first().map(|commit| &commit.email) else {
        return Ok(None);
    };
    if !is_one_person_s(email) {
        return Ok(Some(Upkeep::default()));
    }
    let alone = line
        .commits
        .iter()
        .take_while(|c| c.email == *email)
        .count();
    // What was pushed before the history was last replaced may not be what
    // the mirror was sent then.
    let dated: Vec<(usize, i64)> = pushes
        .iter()
        .take_while(|push| push.adds)
        .filter_map(|push| {
            let mut commits = line.commits.iter();
            Some((commits.position(|c| c.id == push.commit)?, push.at))
        })
        .collect();
    let first = |is_theirs: &dyn Fn(usize) -> bool| {
        let theirs = dated.iter().filter(|(commit, _)| is_theirs(*commit));
        theirs.map(|(_, at)| *at).min()
    };
    let upkeep = Upkeep {
        alone_since: first(&|commit| commit < alone),
        first: first(&|commit| line.commits[commit].email == *email),
    };

    let mut submitted = places.submitted(account, settled, ask)?;
    let is_theirs = submitted.remove(base).is_some() && line.first_email() == Some(email);
    if is_theirs {
        return Ok(Some(upkeep));
    }
    // People change addresses, so those submitted nearest in time come first.
    let around = upkeep.alone_since.unwrap_or(last.at);
    let mut others: Vec<(String, i64)> = submitted.into_iter().collect();
    others.sort_by_key(|(_, at)| at.abs_diff(around));
    for (other, _) in others.iter().take(MOST_OTHERS) {
        let commits = match places.commits(other, ask) {
            Err(Failure::NotFound) => continue,
            commits => commits?,
        };
        let tip = commits.first().map_or("", |commit| &commit.id);
        if Line::back_from(tip, &commits).first_email() == Some(email) {
            return Ok(Some(upkeep));
        }
    }
    Ok(Some(Upkeep::default()))
}

/// Whether `email`, in lower case, can tell one person from another: not when
/// git made it up from a computer's name or gives it as its example, nor when a
/// service signs with it for everyone who uses it.
fn is_one_person_s(email: &str) -> bool {
    let (local, domain) = email.rsplit_once('@').unwrap_or_default();
    if !domain.contains('.') || domain.ends_with(".localdomain") || domain == "example.com" {
        return false;
    }
    if local.contains("[bot]") || local.contains("github-actions") {
        return false;
    }
    let (name, tag) = local.split_once('+').unwrap_or((local, ""));
    let is_github_account = domain == "users.noreply.github.com"
        && !tag.is_empty()
        && name.bytes().all(|byte| byte.is_ascii_digit());
    let mut words = name.split(|c: char| !c.is_ascii_alphanumeric());
    is_github_account
        || !words.any(|word| {
            word.ends_with("bot")
                || word.ends_with("reply")
                || matches!(
                    word,
                    "action"
                        | "actions"
                        | "automation"
                        | "build"
                        | "builder"
                        | "ci"
                        | "jenkins"
                        | "release"
                        | "releases"
                )
        })
}

/// A push, as the mirror received it.
struct Push {
    /// In seconds since the Unix epoch.
    at: i64,
    /// The last commit pushed.
    commit: String,
    /// Whether it only added to the history.
    adds: bool,
}

struct Commit {
    id: String,
    parents: Vec<String>,
    /// Of who committed it, in lower case: who wrote it may be someone whose
    /// patch the maintainer took.
    email: String,
}

/// A package's commits from one back, for as long as each has one parent: what
/// a merge brings in was not pushed when what it joins was.
struct Line<'c> {
    commits: Vec<&'c Commit>,
}

impl<'c> Line<'c> {
    fn back_from(last: &str, commits: &'c [Commit]) -> Self {
        let mut by_id: HashMap<&str, &Commit> = commits
            .iter()
            .map(|commit| (commit.id.as_str(), commit))
            .collect();
        let mut line = Vec::new();
        let mut next = by_id.remove(last);
        while let Some(commit) = next {
            line.push(commit);
            next = match commit.parents.as_slice() {
                [parent] => by_id.remove(parent.as_str()),
                _ => None,
            };
        }
        Self { commits: line }
    }

    /// The address on the package's first commit, if the line reaches it.
    fn first_email(&self) -> Option<&'c String> {
        let first = self.commits.last()?;
        first.parents.is_empty().then_some(&first.email)
    }
}

impl Places {
    /// The last pushes to `base`, the latest first.
    fn pushes(
        &self,
        base: &str,
        ask: &mut dyn FnMut(&str) -> Result<Vec<u8>, Failure>,
    ) -> Result<Vec<Push>, Failure> {
        #[derive(Deserialize)]
        struct Activity {
            #[serde(rename = "ref")]
            branch: String,
            after: String,
            timestamp: Timestamp,
            #[serde(rename = "activity_type")]
            kind: String,
        }
        let branch = format!("refs/heads/{base}");
        let url = format!(
            "{}/activity?ref=refs/heads/{}&per_page=100",
            self.mirror,
            percent_encode(base)
        );
        let activity: Vec<Activity> = parse(&url, &ask(&url)?)?;
        let mut pushes: Vec<Push> = activity
            .into_iter()
            .filter(|activity| activity.branch == branch)
            .map(|activity| Push {
                at: activity.timestamp.as_second(),
                commit: activity.after,
                adds: matches!(&*activity.kind, "push" | "branch_creation"),
            })
            .collect();
        pushes.sort_by_key(|push| Reverse(push.at));
        Ok(pushes)
    }

    /// The last commits to `base`, the latest first.
    fn commits(
        &self,
        base: &str,
        ask: &mut dyn FnMut(&str) -> Result<Vec<u8>, Failure>,
    ) -> Result<Vec<Commit>, Failure> {
        #[derive(Deserialize)]
        struct Listed {
            sha: String,
            commit: Signed,
            parents: Vec<Parent>,
        }
        #[derive(Deserialize)]
        struct Signed {
            committer: Person,
        }
        #[derive(Deserialize)]
        struct Person {
            email: String,
        }
        #[derive(Deserialize)]
        struct Parent {
            sha: String,
        }
        let url = format!(
            "{}/commits?sha={}&per_page=100",
            self.mirror,
            percent_encode(base)
        );
        let listed: Vec<Listed> = parse(&url, &ask(&url)?)?;
        Ok(listed
            .into_iter()
            .map(|listed| Commit {
                id: listed.sha,
                parents: listed.parents.into_iter().map(|p| p.sha).collect(),
                email: listed.commit.committer.email.to_lowercase(),
            })
            .collect())
    }

    /// The packages `account` submitted before `settled`, and when.
    fn submitted(
        &self,
        account: &str,
        settled: i64,
        ask: &mut dyn FnMut(&str) -> Result<Vec<u8>, Failure>,
    ) -> Result<BTreeMap<String, i64>, Failure> {
        let url = format!(
            "{}/search/{}?by=submitter",
            self.rpc,
            percent_encode(account)
        );
        let found = parse_aur_answer(&ask(&url)?, "search")
            .map_err(|error| Failure::unavailable(&url, error))?;
        Ok(found
            .into_iter()
            .filter(|package| (1..=settled).contains(&package.first_submitted))
            .map(|package| (package.package_base, package.first_submitted))
            .collect())
    }
}

fn parse<T: for<'de> Deserialize<'de>>(url: &str, body: &[u8]) -> Result<T, Failure> {
    serde_json::from_slice(body).map_err(|error| Failure::unavailable(url, error))
}

#[cfg(test)]
mod tests {
    use super::{DAY, Failure, HOUR, MOST_AN_HOUR, Places, Record};
    use crate::sources::{AurPackage, Unavailable, Upkeep};
    use jiff::Timestamp;
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    const NOW: i64 = 1_798_800_000;

    /// Each commit's name, its parents' and its committer's address, the last
    /// one first.
    type Commits = &'static [(&'static str, &'static [&'static str], &'static str)];

    /// The mirror and the AUR as the maintainer `keeper` left them. Times are
    /// in days ago.
    #[derive(Clone, Copy)]
    struct Told {
        pushes: &'static [(i64, &'static str, &'static str)],
        commits: Commits,
        /// The packages `keeper` submitted, each with its commits.
        submitted: &'static [(&'static str, i64, Commits)],
        modified: i64,
    }

    impl Told {
        /// What is at `url`, in the shape GitHub and the AUR answer with.
        fn at(&self, url: &str) -> Value {
            let commits = |commits: Commits| -> Value {
                let listed = commits.iter().map(|(id, parents, email)| {
                    let parents: Vec<Value> = parents.iter().map(|p| json!({"sha": p})).collect();
                    json!({
                        "sha": id,
                        "commit": {
                            "author": {"name": "Keeper", "email": "author@example.org", "date": "2015-01-01T00:00:00Z"},
                            "committer": {"name": "Keeper", "email": email, "date": "2015-01-01T00:00:00Z"},
                        },
                        "parents": parents,
                    })
                });
                listed.collect()
            };
            if url.contains("/activity?ref=refs/heads/tool&") {
                let listed = self.pushes.iter().map(|(days, commit, kind)| {
                    json!({
                        "before": "0", "after": commit, "ref": "refs/heads/tool",
                        "timestamp": Timestamp::from_second(NOW - days * DAY).unwrap().to_string(),
                        "activity_type": kind,
                        "actor": {"login": "archlinux-github"},
                    })
                });
                listed.collect()
            } else if url.contains("/commits?sha=tool&") {
                commits(self.commits)
            } else if url.ends_with("/search/keeper?by=submitter") {
                let results: Vec<Value> = self
                    .submitted
                    .iter()
                    .map(|(name, days, _)| {
                        json!({"Name": name, "PackageBase": name, "Version": "1-1", "FirstSubmitted": NOW - days * DAY})
                    })
                    .collect();
                json!({"type": "search", "resultcount": results.len(), "results": results})
            } else {
                let mut submitted = self.submitted.iter();
                let other = submitted.find(|(name, ..)| url.contains(&format!("sha={name}&")));
                commits(other.expect("a package it submitted").2)
            }
        }
    }

    fn places() -> Places {
        Places {
            mirror: "https://api.github.com/repos/archlinux/aur".to_owned(),
            rpc: "https://aur.archlinux.org/rpc/v5".to_owned(),
        }
    }

    fn package(base: &str, modified: i64) -> AurPackage {
        AurPackage {
            name: base.to_owned(),
            package_base: base.to_owned(),
            maintainer: Some("keeper".to_owned()),
            last_modified: modified,
            ..AurPackage::default()
        }
    }

    const OTHER: Commits = &[
        ("o2", &["o1"], "new@keeper.org"),
        ("o1", &[], "k@keeper.org"),
    ];

    /// `keeper` took the package over from `before` 200 days ago, and submitted
    /// another 300 days ago.
    const KEPT: Told = Told {
        pushes: &[(1, "k3", "push"), (200, "k1", "push"), (400, "b1", "push")],
        commits: &[
            ("k3", &["k2"], "K@Keeper.org"),
            ("k2", &["k1"], "k@keeper.org"),
            ("k1", &["b1"], "k@keeper.org"),
            ("b1", &[], "b@before.org"),
        ],
        submitted: &[("other", 300, OTHER)],
        modified: 1,
    };

    #[test]
    #[expect(clippy::too_many_lines, reason = "a table of histories")]
    fn only_dated_pushes_tied_to_the_account_count() {
        let cases: [(&str, Told, Option<i64>, Option<i64>); 13] = [
            ("kept alone", KEPT, Some(200), Some(200)),
            (
                "its own submission",
                Told {
                    pushes: &[(1, "k2", "push"), (150, "k1", "branch_creation")],
                    commits: &[("k2", &["k1"], "k@keeper.org"), ("k1", &[], "k@keeper.org")],
                    submitted: &[("tool", 150, &[])],
                    ..KEPT
                },
                Some(150),
                Some(150),
            ),
            (
                "taken over by one who signs as the maintainer before",
                Told {
                    submitted: &[("other", 300, &[("o1", &[], "thief@example.org")])],
                    ..KEPT
                },
                None,
                None,
            ),
            (
                "taken over by an account that submitted nothing",
                Told {
                    submitted: &[],
                    ..KEPT
                },
                None,
                None,
            ),
            (
                "another package submitted lately, to match",
                Told {
                    submitted: &[("other", 20, OTHER)],
                    ..KEPT
                },
                None,
                None,
            ),
            (
                "a submitter who is back, signing as the one between",
                Told {
                    submitted: &[("tool", 400, &[])],
                    ..KEPT
                },
                None,
                None,
            ),
            (
                "years of commits made up and pushed at once",
                Told {
                    pushes: &[(1, "k3", "push"), (400, "b1", "push")],
                    ..KEPT
                },
                Some(1),
                Some(1),
            ),
            (
                "left and came back",
                Told {
                    pushes: &[(1, "k3", "push"), (30, "b2", "push"), (200, "k1", "push")],
                    commits: &[
                        ("k3", &["b2"], "k@keeper.org"),
                        ("b2", &["k1"], "b@before.org"),
                        ("k1", &[], "k@keeper.org"),
                    ],
                    ..KEPT
                },
                Some(1),
                Some(200),
            ),
            (
                "its history replaced",
                Told {
                    pushes: &[
                        (1, "k3", "push"),
                        (2, "k2", "force_push"),
                        (200, "k1", "push"),
                    ],
                    ..KEPT
                },
                Some(1),
                Some(1),
            ),
            (
                "another history merged in",
                Told {
                    commits: &[
                        ("k3", &["b1", "k1"], "k@keeper.org"),
                        ("k1", &["b1"], "k@keeper.org"),
                        ("b1", &[], "b@before.org"),
                    ],
                    ..KEPT
                },
                Some(1),
                Some(1),
            ),
            (
                "an address git made up",
                Told {
                    pushes: &[(1, "k2", "push"), (200, "k1", "push")],
                    commits: &[
                        ("k2", &["k1"], "root@localhost"),
                        ("k1", &[], "root@localhost"),
                    ],
                    submitted: &[("tool", 200, &[])],
                    ..KEPT
                },
                None,
                None,
            ),
            (
                "a push the mirror has not received",
                Told {
                    modified: 0,
                    ..KEPT
                },
                None,
                None,
            ),
            (
                "not in the mirror",
                Told {
                    pushes: &[],
                    ..KEPT
                },
                None,
                None,
            ),
        ];
        for (case, told, alone_since, first) in cases {
            let upkeep = Record::default().upkeep(
                &places(),
                &package("tool", NOW - told.modified * DAY),
                NOW - 90 * DAY,
                NOW,
                &mut |url| Ok(told.at(url).to_string().into_bytes()),
            );

            let ago = |days: Option<i64>| days.map(|days| NOW - days * DAY);
            let expected = Upkeep {
                alone_since: ago(alone_since),
                first: ago(first),
            };
            assert_eq!(upkeep, expected, "{case}");
        }
    }

    #[test]
    fn an_address_a_service_signs_with_for_many_is_no_one_s() {
        let of_all = [
            "bot@goreleaser.com",
            "Bot+release@GoReleaser.com",
            "goreleaserbot@example.net",
            "49699333+dependabot[bot]@users.noreply.github.com",
            "41898282+github-actions[bot]@users.noreply.github.com",
            "github-actions@github.com",
            "actions@users.noreply.github.com",
            "noreply@github.com",
            "No-Reply@forge.org",
            "ci@forge.org",
            "svc-core-bot_1@forge.org",
        ];
        let of_one = [
            "k@keeper.org",
            "keeper+aur@mail.org",
            "1234+keeper@users.noreply.github.com",
            "1234+keeper-ci@users.noreply.github.com",
            "keeper@users.noreply.github.com",
            "cian.build3r@mail.org",
        ];
        let told = |email: &'static str| {
            let body = |url: &str| {
                let mut listed = KEPT.at(url);
                for commit in listed.as_array_mut().into_iter().flatten() {
                    if let Some(signed) = commit.get_mut("commit") {
                        signed["committer"]["email"] = email.into();
                    }
                }
                listed.to_string().into_bytes()
            };
            let package = package("tool", NOW - DAY);
            let mut record = Record::default();
            record.upkeep(&places(), &package, NOW - 90 * DAY, NOW, &mut |url| {
                Ok(body(url))
            })
        };
        for email in of_all {
            assert_eq!(told(email), Upkeep::default(), "{email}");
        }
        for email in of_one {
            assert!(told(email).alone_since.is_some(), "{email}");
        }
    }

    /// How many requests a check of `packages` at `now` sends to GitHub.
    fn asks(
        record: &mut Record,
        packages: &[AurPackage],
        now: i64,
        answer: &dyn Fn(&str) -> Result<Vec<u8>, Failure>,
    ) -> usize {
        let mut asked = 0;
        for package in packages {
            record.upkeep(&places(), package, now - 90 * DAY, now, &mut |url| {
                asked += usize::from(url.starts_with(super::GITHUB_API));
                answer(url)
            });
        }
        asked
    }

    #[test]
    fn github_is_asked_little_and_not_again_for_what_it_told() {
        let kept = |url: &str| Ok(KEPT.at(url).to_string().into_bytes());
        let tool = [package("tool", NOW - DAY)];
        let mut record = Record::default();
        assert_eq!(asks(&mut record, &tool, NOW, &kept), 3);
        let mut record: Record =
            serde_json::from_slice(&serde_json::to_vec(&record).unwrap()).unwrap();
        assert_eq!(asks(&mut record, &tool, NOW + 60 * DAY, &kept), 0);

        let fifty: Vec<AurPackage> = (0..50).map(|n| package(&format!("p{n}"), 1)).collect();
        let nothing = |_: &str| Ok(b"[]".to_vec());
        let mut record = Record::default();
        let hours: BTreeMap<i64, usize> = (0..4)
            .map(|hour| {
                (
                    hour,
                    asks(&mut record, &fifty, NOW + hour * (HOUR + 1), &nothing),
                )
            })
            .collect();
        assert!(
            hours.values().all(|&asked| asked <= MOST_AN_HOUR),
            "{hours:?}"
        );
        assert_eq!(hours.values().sum::<usize>(), 50);
    }

    #[test]
    fn once_github_gives_no_answer_it_is_left_alone_for_a_while() {
        let limited = |_: &str| Err(Failure::Limited { until: NOW + 1_800 });
        let down = |url: &str| Err(Failure::Unavailable(Unavailable::new(url, "offline")));
        let odd = |_: &str| Ok(b"{\"message\": \"Something else\"}".to_vec());
        let packages = [package("tool", 1), package("other", 1)];
        for (answer, back) in [
            (&limited as &dyn Fn(&str) -> Result<Vec<u8>, Failure>, 1_800),
            (&down, 60),
            (&odd, 60),
        ] {
            let mut record = Record::default();

            assert_eq!(asks(&mut record, &packages, NOW, answer), 1);
            assert_eq!(asks(&mut record, &packages, NOW + back - 1, answer), 0);
            assert_ne!(asks(&mut record, &packages, NOW + back, answer), 0);
        }
    }
}
