# Linux receive proof (not product source)

This patch is an isolated experimental research artifact for issue #34-E.
It was authored against the reviewed UX baseline
e38f19267088343ff909fe528c2be3beb4950eb4 and tested in a separate checkout.
Do not apply automatically, expose on v3, change device rights, or enable
phone-to-PC writes. The Linux-specific proof does not implement Windows
receive and cannot provide complete local adversarial directory isolation.

The patch includes 8 new tests, 63 passing ordinary shared-core tests and
Clippy with `-D warnings`. Review the MOBILE_RECEIVE_EXPERIMENTAL.md
inside the patch for deployment boundaries, exact descriptor-relative
anonymous staging and remaining Windows/Unix race, cancellation and
automatic-archive exclusions.
