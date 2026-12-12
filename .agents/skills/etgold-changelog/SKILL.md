---
name: etgold-changelog
description: Decide whether an ETGold website changelog post is due and write or update release highlights in website/blog.html for a major release, minor release or group of notable patches. Use for the release blog and patch roundups. Routine per-version CHANGELOG.md maintenance is separate.
---

# ETGold release blog

## Decide what deserves a post

Read the archive and articles in `website/blog.html` alongside `CHANGELOG.md`.
Check published versions and dates with
`rtk gh release list --limit 50 --json tagName,publishedAt,isDraft,isPrerelease`.
Use `rtk gh release view vX.Y.Z` for details. A tag or a version in Cargo.toml
alone does not establish that a release shipped.

- Give a stable major or minor release its own post, including 0.x.0 releases.
- For a patch roundup, look for at least two previously uncovered patch releases
  in the same minor series with meaningful changes for players, mappers or hosts.
  A cluster of fixes for a common problem can make a good story. Routine version
  bumps, formatting and CI work do not qualify.
- A single patch waits for a later roundup. If nothing qualifies, leave the
  site unchanged and tell the user what is waiting and why.
- Check existing ranges before writing. Update an existing post for corrections.
  Avoid covering the same change twice. If asked for an advance draft, keep
  unreleased material out of the published archive.

## Write the entry

Use the release notes and corresponding changelog sections as sources. Resolve
unclear details with the relevant docs or `rtk git log vPREVIOUS..vLAST --oneline`.
Distinguish Classic, Native and mod-specific changes where it affects readers.
Describe what people can do now, which problem went away and any steps they
need to take. Choose a concrete headline, a short opening and a few paragraphs
with descriptive subheadings. Keep the technical inventory in `CHANGELOG.md`.

## Edit the static page

1. Use the closest existing article in `website/blog.html` as a template.
   Insert the article and its matching `.blog-archive` link in newest-first order.
2. Give the article a stable ID like `v0-4-0` or `v0-3-1-to-0-3-3`. Point both
   the archive link and the headline permalink at that exact fragment.
3. In `.post-meta`, show the version or inclusive range. Use the final covered
   release's UTC publication date for the visible date and ISO `datetime`.
   Link the article footer to each covered GitHub release.
4. Review the edited markup for duplicate IDs, mismatched links, escaped HTML
   and unsupported claims. The homepage links to the archive, and the staging
   script already copies root HTML files. Individual posts need no new sitemap
   entry. Follow AGENTS.md for local checks.

Report the covered versions and the article link. Creating an entry does not
deploy the site, cut a release or require changing the workspace version.
