# Security policy

## Reporting a vulnerability

Please report suspected vulnerabilities through GitHub's private vulnerability
reporting: open the **Security** tab of this repository and choose **Report a
vulnerability**. The report is visible only to the maintainer and to you.

Do not open a public issue for a security problem, and do not include the
details in a pull request.

Please include:

- what the problem is and which crate, file or test shows it;
- the version or commit you tested;
- the smallest reproducer you have;
- what an attacker gains (for example: a player reads the unexplored fog, a
  crafted document crashes the projection, a guest extension escapes its
  sandbox).

## What is in scope

This repository is the domain: map documents, the fog, the players' snapshot,
the projection, the draw list and the extension ABI. Useful reports include a
way for one party at the table to see what they should not (the players'
view, a hidden token, an unpublished stroke), a document that makes the
projection or merge rules misbehave, and a way for an extension guest to
reach outside the sandbox the host gives it.

## What to expect

This is a pre-release project with one maintainer. Reports are read as soon
as they can be, and a fix is prepared before any public note is written. No
bug bounty is offered. The latest commit on `main` is the supported version;
older snapshots are not patched.
