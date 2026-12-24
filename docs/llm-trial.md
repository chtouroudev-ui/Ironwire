# Can a language model write an application with it?

[`llms.txt`](../llms.txt), the [`AGENTS.md`](../framework/starter/AGENTS.md) of a new application and the
[recipes](../framework/examples/recipes) are written for language models. This is how that was tried, on 2026-12-24,
what went wrong, and what was changed.

## The trial

A fresh session of a model, which had never seen Ironwire and was told so, got a clone, a PostgreSQL, a NATS server and
the task. It began at `llms.txt`. It could read the documents, the examples, `framework/api/` and what the compiler said,
but not the sources of the framework, and could not search the web. Nobody helped. At the end it had to say where it had
guessed, and what it had written that does not exist.

| | Task | Model | Documents | Works | The tests passed at build |
|---|---|---|---|---|---|
| 1 | Bookings of rooms: access tokens, roles, no two at the same time, events, tests | a large Claude model | first version | yes, 7 tests | 3 |
| 2 | Lists of tasks: access tokens, a filter, an admin's count, events to a history, tests | a small Claude model | first version | yes, 7 tests | 8 |
| 3 | the same as 2 | the same small one, a new session | corrected | yes, 4 tests | 2 |

**None of the three wrote a function that does not exist.** All said that the table of mistakes in `AGENTS.md`, and
`events.rs` and `tokens.rs` among the recipes, had helped the most. The third made no mistake with the framework.

## Where they stopped or guessed, and what was changed

- **Dates and times** were nowhere. There is a recipe now, `bookings.rs`. Both models took `chrono`, which nobody
  maintains any more; the recipe uses `time`, and `AGENTS.md` says so. (The third trial was before that change.)
- **No two at the same time**: PostgreSQL can forbid that with `EXCLUDE`, but it was a 500. It is a 409 now, and
  `bookings.rs` shows it, and a lock on a row for a rule that the database cannot keep.
- **Tests with real access tokens** needed an issuer that each wrote or left out. `ironwire-security` has one now, behind
  the feature `testing`: `TestIssuer`.
- **There are two kinds of transactions**, and `publish` takes only one of them. `AGENTS.md` says which, with an example.
- **`TestNats` was not in `framework/api/`**, of which `AGENTS.md` says that what is not there does not exist.
- **A role for one method of a path**, the order of the arguments, what a name of a consumer may be, a filter that may be
  left out: `AGENTS.md` says it. For the last one, the compiler proposes `AssertSqlSafe`, which is wrong here.
- **A test that fails with a 500 does not say why**, unless it sets up the log. `AGENTS.md` says so.
- **An application made by hand** outside the clone lacked the version of Rust and the way to the core.
  `llms.txt` says what `scripts/new-app.sh` does about it.
- An example in the documents used `?` where only `.map_err(DataError::from)?` gives the right status.

## What this does not show

- Three sessions are few. Another one can stumble where these did not.
- All were models of one maker. Others were not tried.
- The tasks fit what the framework has. Nobody was asked for something that it lacks, to see whether the model says so.
- The model wrote its own tests. The results were read, but not attacked: this says that such a program works, not that it
  is safe.
- The models could read a whole clone. One that only has a web page was not tried.
- The applications of these trials are not kept in the repository.
