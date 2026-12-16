# Contributing policy

## External contributions

Thank you for your interest in improving the Sentry Rust SDK.

This section explains how you can contribute most effectively as an external contributor and what our expectations around external contributions are.

### Report bugs and request features with an issue

We **strongly prefer issues over pull requests**. If you find a bug or want a new feature or improvement, [open an issue](https://github.com/getsentry/sentry-rust/issues/new/choose) with the matching form and fill in as many fields as you can.

Most changes fall into one of two categories: changes that we can implement quickly once we understand the problem, and changes where we prefer to design the solution ourselves. In both cases, a clear issue helps us more than a pull request.

#### Tell us why it matters to you

We appreciate knowing what led you to open an issue. For a bug, tell us how you encountered it, for example in a project that uses the SDK. For a feature request, tell us why the feature is important to you.

While sharing why an issue matters is optional, it helps us understand and prioritize your request.

### Report security issues privately

If you identify a security issue, please report it according to our [security policy](https://github.com/getsentry/sentry-rust/security/policy).

> [!CAUTION]
> Please do not open issues or pull requests for security vulnerabilities, as doing so exposes the vulnerability before a fix is released.

### Pull request guidelines

Although we generally prefer external contributors open issues, we continue to allow external contributors to submit pull requests.

We only accept genuine, high-quality pull requests, which observe the following guidelines:

1. **Human authored.** Every PR must have a human author. You may, of course, use AI tools to write the code, but there must be a real human behind the changes.
2. **Understood by the author.** You, as the human author, must understand every line of the PR and be able to explain it if asked. If you don't understand a line, or are uncertain in the approach, you must transparently indicate this in the PR description. See [every line has an owner](https://develop.sentry.dev/sdk/getting-started/principles/#every-line-has-an-owner).
3. **Linked to an issue.** All PRs, which are fixing anything nontrivial, should be linked to an issue. Please open an issue before the PR if no issue exists yet.

> [!NOTE]
> We may close PRs when we believe they violate any of these guidelines. 

We may also close a pull request without reviewing it when we believe working from the linked issue is more appropriate, for example because we want to design the solution ourselves. If this happens, the closure is not a judgement on the quality of your work. However, this is one more reason we recommend opening an issue instead of PRs: it saves you the time of writing code we may not use.

### Contribution farming is prohibited

We do not accept contributions when we suspect that the primary motivation for submitting them is to increase contribution numbers. If improving the SDK is not your primary motivation for contributing, please do not contribute. We will close such contributions without explanation.
