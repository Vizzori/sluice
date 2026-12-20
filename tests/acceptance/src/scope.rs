//! What the acceptance suite runs, and what it leaves out and why. loam generates Gherkin for
//! every FEAT-0 sluice requirement; the suite runs every scenario except the ones listed here,
//! and prints this list at the start of every run.

/// Requirements FEAT-2 (in flight, not approved) replaces with MODIFIED versions. Their
/// scenarios are not run until FEAT-2 settles what they say.
pub const DEFERRED: &[(&str, &[&str], &str)] = &[
    (
        "SLUICE-TEAMS",
        &[
            "A team is created and can be read back",
            "Sending the same team twice changes nothing",
            "A lower budget applies to the next request",
            "A model taken away is refused at once",
            "A team sluice cannot serve is refused",
        ],
        "FEAT-2 replaces it (a parent pool, lanes, groups, owners, a company currency and \
         404 pool_unknown). putTeam is still used as a fixture with FEAT-0's Team schema.",
    ),
    (
        "SLUICE-ARCH-KEYS-IN-CORE",
        &[
            "A compromised edge yields no provider key",
            "No provider key in the store or the logs",
            "An expired certificate opens nothing",
        ],
        "FEAT-2 replaces it (a third edge, the person edge, and the ledger join the parts the \
         core trusts).",
    ),
    (
        "SLUICE-ARCH-BROKER",
        &[
            "A ticket is checked before it buys a key",
            "The trusted edge exchanges no ticket",
            "Two concurrent exchanges of one ticket make one key",
            "Only the edges reach the broker",
        ],
        "FEAT-2 replaces it (the broker also exchanges OIDC ID tokens for person keys, and \
         accepts the person edge).",
    ),
];

/// Scenarios the suite does not run at the integration level, with the level that covers them.
pub const NOT_INTEGRATION: &[(&str, &str, &str)] = &[
    (
        "The attempt network cannot reach the trusted edge",
        "deployment check",
        "Which network can open a connection to which listener is the deployment's network \
         policy, not sluice's behaviour; one host running every part cannot show it. The \
         product side (no client certificate, no connection) is covered by \"A caller without \
         the certificate is turned away\".",
    ),
    (
        "A price change waits for review",
        "repository control and CI",
        "Review by a person is a CODEOWNERS rule on prices/, and the reference test against the \
         providers' published prices is a CI job that lands with the real price table. A running \
         core cannot tell a reviewed table from an unreviewed one: it prices from the copy built \
         into it.",
    ),
];

/// Whether the scenario named `name`, with these tags, is run.
pub fn runs(name: &str, tags: &[String]) -> bool {
    let name = name.trim();
    let deferred = DEFERRED.iter().any(|(id, names, _)| {
        names.contains(&name) || tags.iter().any(|t| t.trim_start_matches('@') == *id)
    });
    let elsewhere = NOT_INTEGRATION.iter().any(|(n, _, _)| *n == name);
    !(deferred || elsewhere)
}

#[expect(clippy::print_stdout, reason = "a run says what it leaves out")]
pub fn print() {
    println!("sluice acceptance suite: scenarios not run here");
    for (id, names, why) in DEFERRED {
        println!("  deferred {id} ({} scenarios): {why}", names.len());
    }
    for (name, level, why) in NOT_INTEGRATION {
        println!("  {level}: \"{name}\": {why}");
    }
    println!();
}
