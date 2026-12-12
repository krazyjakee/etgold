#!/usr/bin/env bash
# Assemble a static site or refresh a gh-pages worktree without removing CNAME or older URLs.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
site=${1:?Usage: bash scripts/stage_website.sh OUTPUT_DIRECTORY}

mkdir -p "$site/assets"
cp "$root"/website/{*.html,*.js,*.css,robots.txt,sitemap.xml} "$site/"
cp -R "$root/website/assets/." "$site/assets/"
# Share the manual with release packages and the preview image with the README.
cp "$root/docs/html/index.html" "$site/manual.html"
cp "$root/docs/assets/banner.jpg" "$site/assets/banner.jpg"
