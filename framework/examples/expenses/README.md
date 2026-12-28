# Shared expenses

An application for friends who travel or live together: who paid for what, and who owes whom. It is the first one here
that is meant to be used and not only read, to see what Ironwire lacks. **It is unproven**, like the framework that it
is built on, and nobody from outside has reviewed either. Use it with people whom you know, and write nothing
into it that must stay secret.

## What it does

- A group has a name and a currency. Whoever has its link can join; the link ends after 7 days, or when a member makes a new one.
- An expense is shared by parts: 1 for each, 0 for who has no part in it, 2 for who pays for two.
- The page of a group says who pays whom so that all are even, in fewer payments than there are people. One of the two says that it is paid.
- An open page shows what others change.
- What is deleted counts no more, and stays on the page with the name of who deleted it. Every member can delete.

Amounts are whole cents (or whatever the smallest unit is) and never rounded. The shares of an expense always add up to it. A form that is sent twice
counts once, and two who press "It is paid" at the same time make one payment.

## Try it on this machine

From the root of the repository, with Docker and cargo:

    scripts/fetch-core.sh
    scripts/postgres.sh start
    cd framework
    (. ./.postgres.env && DATABASE_URL=$TEST_DATABASE_URL cargo run -p expenses --example try)

Then open http://localhost:8080/try. It signs you in as one of three people without any proof, so it only listens on 127.0.0.1.
A second person needs another browser, or a private window.

Its tests, with that database:

    (. ./.postgres.env && export TEST_DATABASE_URL && cargo test -p expenses -- --include-ignored)

## For others

It needs a PostgreSQL, HTTPS in front of it, and an OpenID Connect provider for the sign-in, such as Google or Keycloak:

| Setting | |
|---|---|
| `APP_URL` | where it is, for the links of invitations: `https://expenses.example` |
| `DATABASE_URL` | the PostgreSQL |
| `OIDC_ISSUER`, `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET` | the provider |
| `OIDC_REDIRECT_URL` | `https://expenses.example/callback` |
| `OIDC_SCOPES` | `profile` is enough: it uses the name and not the e-mail address |
| `SESSION_KEYS` | `openssl rand -hex 32` |

[The other settings](../../README.md#an-application) are those of the framework. Run one instance: the events for open pages are in its memory.

- The log has the path of each request, and so the links of invitations. Who can read the log can join until a link ends.
- Whoever the provider lets in can sign in and make groups of their own. They see no group that they were not invited to.

## What it does not do

Change an expense (delete it and write it again), leave or delete a group, people without an account, several currencies in one group, more than one language, and
mails. The page shows the newest 200 expenses and payments; the balances count all. "Today" is the day in UTC.

## What it has shown about Ironwire

What this application had to do by itself, or could not do:

- **Files of the application**, here a style sheet and a script: there is nothing for them, so each is a route with `include_str!`, without a cache.
- **Going to the sign-in** and back to the page that was asked for: each application has to write that argument itself (`Person` in
  `src/pages.rs`), and `on_error` cannot do it, since it does not see the request.
- **Several values with one name** in a form, as from a list of boxes: here, each person is a field of its own, `parts_7`, and the handler reads a map.
- **Pages in several languages.**
- **The claims of a user in a test**, such as the name: `AuthUser::new` has no way to set them, so the tests write the name into the database.
- **A secret in a path** is in the access log, and there is no way to leave it out for one route.
