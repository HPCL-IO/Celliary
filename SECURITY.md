# Security policy

Celliary holds the keys to a whole fleet: the root of trust, admin key files, OpenBao unseal shares and application secrets. Please report anything that could weaken them privately.

## Reporting a vulnerability

Use GitHub's private vulnerability reporting: [report a vulnerability](https://github.com/HPCL-IO/Celliary/security/advisories/new), or open the repository's **Security** tab and choose **Report a vulnerability**. Do not open a public issue, pull request or discussion for a vulnerability.

Please include:

- the version or commit you tested;
- the component (agent, node API, panel API, panel, CLI, SDK, journal, a duty);
- the steps to reproduce it, and what an attacker gains;
- any proof of concept, logs or configuration that help, with your own secrets removed.

We will confirm the report in the advisory, keep you informed while it is fixed, and credit you in the advisory unless you ask not to be named.

## Supported versions

Fixes go into the latest release, and the latest release is the supported one.

## Scope

In scope: everything in this repository, including the signed node API between agents, the journal and its signatures, sign-in and sessions of the panel, key files, the firewall and OpenZiti policies Celliary generates, and the handling of secrets by its duties.

Out of scope: vulnerabilities in the third-party tools Celliary runs (OpenZiti, Envoy, OpenBao, etcd, PostgreSQL, Patroni, SeaweedFS, GreptimeDB, Apache Iggy and others) belong to their own projects, unless Celliary configures or uses them in an unsafe way.
