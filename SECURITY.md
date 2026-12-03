# Security Policy

This policy covers the Foxglove SDK packages published from this repository: the Rust crates, the Python packages, the C and C++ libraries, the C++ data loader package, the `@foxglove/schemas` TypeScript package, and the ROS packages `foxglove_bridge` and `foxglove_msgs`.

## Reporting a vulnerability

Please do not report security vulnerabilities in public issues, discussions, or pull requests.

Report them privately through GitHub: open the [Security tab](https://github.com/foxglove/foxglove-sdk/security) of this repository and click **Report a vulnerability**. See GitHub's [documentation on privately reporting a security vulnerability](https://docs.github.com/en/code-security/security-advisories/guidance-on-reporting-and-writing-information-about-vulnerabilities/privately-reporting-a-security-vulnerability) for details.

A useful report includes:

- The affected package and version, for example the `foxglove` Rust crate 0.32.0, the `foxglove-sdk` Python package 0.32.0, or `foxglove_bridge` 3.7.0.
- What an attacker can do, and what they need in order to do it.
- A minimal program, client, or file that reproduces the problem, with the configuration it needs, such as the enabled server capabilities, Cargo features, or bridge parameters.
- The platform and toolchain you reproduced it on.

The Python, C and C++ libraries are built on the same Rust core, so one problem often affects several of them. A single report listing all of them is preferred.

## What to expect

- We will acknowledge your report within 5 business days.
- We will tell you whether we consider it a vulnerability, and keep you informed of progress on a fix.
- We aim to release a fix and publish an advisory within 90 days of the report. If we need longer, we will explain why and agree on a date with you.
- We ask that you keep the details private until the advisory is published.

Fixes are announced as [GitHub Security Advisories](https://github.com/foxglove/foxglove-sdk/security/advisories) on this repository, with a CVE where appropriate. We credit reporters in the advisory unless you ask us not to.

## Supported versions

The `foxglove` and `foxglove_derive` Rust crates, the `foxglove-sdk` Python package, the C and C++ libraries, and the C++ data loader package are versioned together and released as SDK releases (`sdk/vX.Y.Z`). The `foxglove_data_loader` Rust crate, `@foxglove/schemas`, `foxglove-schemas-protobuf`, and `foxglove-schemas-flatbuffer` are versioned and released independently. `foxglove_bridge` and `foxglove_msgs` are released together (`ros-vX.Y.Z`), and each `foxglove_bridge` release is built against a specific SDK release.

Security fixes are made to the latest release of each package and published as a new release. A fix to the SDK reaches `foxglove_bridge` users in a new `foxglove_bridge` release. We do not backport fixes to older release lines.

## Scope

The SDK runs inside an application and handles data the application does not control:

- Messages from clients connected to the WebSocket server or through remote access: subscriptions, client-published channels and messages, service calls, parameter requests, asset requests, and the other messages in the protocol. The WebSocket server does not authenticate clients, so anyone who can reach it can send these. Remote access clients connect through the Foxglove platform, and the SDK does not check them itself.
- Files read by data loaders built with the data loader libraries.
- Data that comes from outside the program and that the application passes to the SDK, such as log messages, strings and other fields in messages, images, point clouds, and encoded message payloads.

The SDK is expected to handle any of these, however malformed, without corrupting memory or executing any of it as code.

The SDK does not protect the availability of the program it runs in. If a connected client must not be able to affect your application, run the WebSocket server or remote access gateway in a separate process with its own resource limits.

We treat these as vulnerabilities:

- Memory unsafety, such as out-of-bounds reads or writes and use after free, caused by any input an API accepts. This includes input the API documents as possibly malformed or invalid.
- Arbitrary code execution: the SDK executing any part of a message, schema, file, or other input as code or commands.
- A connected client making the SDK do something the application did not enable, such as using a capability the application did not enable, calling a service the application did not register, sending messages on a channel the client did not advertise, or receiving data or responses meant for another client. Affecting the availability of the program is not in this category.
- A connected client getting around the access controls of `foxglove_bridge`: its `capabilities` setting, its topic, service, parameter, and client topic whitelists, or its asset URI allowlist.
- The SDK reading or writing files other than the ones the application asked it to.

We treat these as ordinary bugs. Please report them in a [public issue](https://github.com/foxglove/foxglove-sdk/issues):

- Malformed data from the application or a file causing an error, exception, or panic that does not corrupt memory.
- Excessive memory or CPU use, such as from large or malformed data the application passes to the SDK.
- A connected client crashing the program the SDK runs in, making it hang, or making it use excessive memory or CPU, unless it does so by corrupting memory.
- The SDK sending or writing data that does not conform to the protocol, file format, or schema it claims to follow.

These are outside this policy:

- Vulnerabilities in third-party dependencies that are not reachable through the SDK. Please report those to the dependency's maintainers.
- Example programs, benchmarks, tests and test utilities, and the source of the documentation.
- Behavior that requires the attacker to already control the program calling the SDK, such as breaking an API's documented requirements on its arguments, for example by passing a dangling pointer or a buffer shorter than its stated length. Data that the application received from outside and passes through an API that accepts it is not in this category.
- A connected client using what the application or `foxglove_bridge` configuration gave it access to, including through handlers the application provides, such as a fetch asset handler that serves files it should not. The `foxglove_bridge` defaults allow clients to reach all topics, services, and parameters, and to publish on any topic.
- The Foxglove app and platform, including the remote access service and the app that runs data loaders.

If you are not sure which category a problem falls into, report it privately and we will sort it out.
