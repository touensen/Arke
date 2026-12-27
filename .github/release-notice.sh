#!/usr/bin/env bash
# Tells each issue a release fixes that the fix is out. The issues are those of each changeset
# ("issues: [312, 1199]"), which the release notes have at the end of its line in a comment the page
# doesn't show, "<!-- issues: 312, 1199 -->". Versions up to 0.14 have them in the text instead,
# "(#N)" or "(#N, #M)" at its end. Pull requests and discussions are skipped.
#
# Each issue gets one comment for the first RC of a version that has its fix and one for that
# version's stable release; a hidden marker plus the release link in the comment keeps later RCs and
# reruns from repeating it, while a later version that fixes the same issue again still says so
# (#129 was fixed in 0.6 and again in 0.7, and 0.7 skipped it). The stable release also
# closes the issue and drops the "fixed in next release" label; an issue reopened after that (the
# marker is there) is left alone. An issue labeled "needs testing" (a fix only the reporter's own
# setup can confirm) is asked to try it instead, and stays open.
#
# The comment quotes what the release says about the issue: its lines in the changelog (a stable
# release) or the changesets (an RC), in the issue's language. That is the Locale line of Arke's
# report when the issue has one; otherwise Chinese when the reporter wrote in Chinese, Japanese or
# Korean and English when in English; both English and Chinese when it can't be told.
#
#   TAG=v0.4.1 GH_REPO=owner/name bash .github/release-notice.sh [--dry-run]
set -euo pipefail
dry_run=false
[ "${1:-}" = "--dry-run" ] && dry_run=true
: "${TAG:?TAG is required}"
: "${GH_REPO:?GH_REPO is required}"

body="$(gh release view "$TAG" --json body --jq .body)"
url="$(gh release view "$TAG" --json url --jq .url)"
version="${TAG#v}"
# What a comment about this version links to: any RC of it for a preview, the release itself for
# stable.
if [ "$(gh release view "$TAG" --json isPrerelease --jq .isPrerelease)" = true ]; then
  seen="/releases/tag/v${version%%-*}-"
  marker="<!-- release-notice:preview -->"
  text="The fix is in the preview [Arke $version]($url). To try it now, set Settings › Updates › Channel to RC; the stable release will follow. If it still happens with it, please send a new problem report from it (Settings › About › Report a problem) and say so here."
else
  seen="/releases/tag/$TAG)"
  marker="<!-- release-notice:stable -->"
  text="The fix is out in [Arke $version]($url). Arke updates itself, or you can get it from the release page. If it still happens for you, please send a new problem report from this version (Settings › About › Report a problem) and say so here."
  ask="A fix is out in [Arke $version]($url). Arke updates itself, or you can get it from the release page. Could you try it and say here whether it works for you? If it still happens, please send a new problem report from this version (Settings › About › Report a problem). This issue stays open until then."
fi

# "<!-- issues: 253, 255 -->", and the older "(#N)", "(#253, #255)" or "(#253 #255)".
refs='<!-- issues: [0-9, ]+ -->|\(#[0-9]+(,? #[0-9]+)*\)'
numbers="$( { grep -oE "$refs" <<<"$body" | grep -oE '[0-9]+' || true; } | sort -nu)"
if [ -z "$numbers" ]; then
  echo "::warning::no issues in the notes of $TAG, nobody was told"
  exit 0
fi

# --- What this version says, per language: one file each of its lines, a wrapped one joined, with
# their issues at the end in either form.
notes="$(mktemp -d)"
trap 'rm -rf "$notes"' EXIT
raw() { gh api -H "Accept: application/vnd.github.raw" "repos/$GH_REPO/contents/$1?ref=$TAG"; }
for lang in en zh-TW zh-CN; do
  file=CHANGELOG.md
  [ "$lang" = en ] || file="CHANGELOG.$lang.md"
  { raw "$file" 2>/dev/null || true; } | tr -d '\r' |
    awk -v v="$version" '
      function done_with() { if (item != "") print item; item = "" }
      item != "" && /^  *[^ ]/ {sub(/^ */, " "); item = item $0; next}
      {done_with()}
      /^## /{f = ($2 == v); h = 0}
      /^### /{h = ($2 == "Highlights" || $2 == "重點" || $2 == "重点")}
      f && !h && /^- /{item = $0}
      END {done_with()}' >"$notes/$lang"
done
if [ ! -s "$notes/en" ]; then
  # An RC: the changelog doesn't have this version yet; its notes are still the changesets, each an
  # English paragraph followed by "<!-- zh-TW -->" and "<!-- zh-CN -->" ones, with the issues in the
  # front matter (or, in the older form, in each text).
  changesets="$(gh api "repos/$GH_REPO/contents/.changeset?ref=$TAG" \
    --jq '.[] | select(.name | endswith(".md")) | select(.name != "README.md") | .name' 2>/dev/null || true)"
  for name in $changesets; do
    { raw ".changeset/$name" 2>/dev/null || true; } | tr -d '\r' | perl -CSD -e '
      my $dir = shift;
      local $/;
      my $s = <STDIN> // "";
      my $front = $s =~ s/\A---\n(.*?)\n---\n//s ? $1 : "";
      my $issues = $front =~ /^issues:\s*\[([\d, ]+)\]/m ? " <!-- issues: $1 -->" : "";
      my @parts = split /^<!--\s*(zh-TW|zh-CN)\s*-->\s*$/m, $s;
      my %by = (en => shift @parts);
      while (@parts) { my $lang = shift @parts; $by{$lang} = shift @parts; }
      for my $lang (qw(en zh-TW zh-CN)) {
        my @lines = grep { /\S/ } split /\n/, ($by{$lang} // "");
        # A highlight starts with its card title ("# Title"): the notes are the text alone.
        shift @lines if @lines && $lines[0] =~ /^#\s/;
        # Its steps ("## Step") are for the page Arke shows after the update.
        for my $i (0 .. $#lines) { if ($lines[$i] =~ /^##\s/) { $#lines = $i - 1; last } }
        my $text = join " ", @lines;
        next unless $text =~ /\S/;
        open my $f, ">>", "$dir/$lang" or die;
        print $f "- $text$issues\n";
      }' "$notes"
  done
fi

# The lines of language $1 about issue $ISSUE, without the "- ", the mark of the line ("`Fixed`")
# and the issues at the end: the comment, or the older "(#N)", of which a merged changeset has
# several: "(#457) (#440, #488)".
lines_for() {
  perl -Mutf8 -CSD -ne '
    my @refs;
    next unless s/^- //;
    s/^`(?:New|Fixed|Changed|新增|修正|修复|改變|改变)`\s+//;
    push @refs, $1 =~ /\d+/g if s/\s*<!-- issues: ([\d, ]+) -->\s*$//;
    unshift @refs, $1 =~ /\d+/g while s/\s*(\(#\d+(?:,? #\d+)*\))\s*$//;
    s/\s+$//;
    print "$_\n" if grep { $_ == $ENV{ISSUE} } @refs;' <"$notes/$1"
}
export ISSUE

# Which language to quote for an issue body (stdin): "<en|zh-TW|zh-CN|both> <rule> <why>".
# (a) Arke's report has a Locale line; (b) the text the reporter wrote, without the template's
# headings, the version fields and the log, is Chinese/Japanese/Korean or English; (c) neither, or
# both about as much.
pick_language() {
  perl -CSD -e '
    local $/;
    my $b = <STDIN> // "";
    $b =~ s/\r//g;
    if ($b =~ /^\s*-\s*Locale:\s*(\S+)/m) {
      my $l = $1;
      my $lang = $l =~ /^zh[-_](TW|HK|MO|Hant)/i ? "zh-TW" : $l =~ /^zh/i ? "zh-CN" : "en";
      print "$lang a Locale $l\n";
      exit;
    }
    my @keep;
    my $skip = 0;
    for (split /\n/, $b) {
      if (/^###\s*(.*)$/) {
        $skip = $1 =~ /^(Arke version|Windows version|System version|Platform|Build|Log|Before you submit)\b/i;
        next;
      }
      push @keep, $_ unless $skip;
    }
    my $t = join "\n", @keep;
    $t =~ s/```.*?```//gs;
    $t =~ s/<!--.*?-->//gs;
    $t =~ s/<[^>]*>//g;
    $t =~ s{https?://\S+}{}g;
    $t =~ s/^_No response_$//mg;
    my $cjk = () = $t =~ /[\x{3040}-\x{30FF}\x{3400}-\x{9FFF}\x{F900}-\x{FAFF}\x{AC00}-\x{D7AF}]/g;
    my $words = () = $t =~ /\b[A-Za-z]{2,}\b/g;
    # Two CJK characters make about one word.
    my $zh = $cjk / 2;
    my $why = "CJK characters $cjk, English words $words";
    if ($cjk == 0 && $words == 0) { print "both c nothing written\n" }
    elsif ($words == 0 || $zh >= 3 * $words) { print "zh-CN b $why\n" }
    elsif ($cjk == 0 || $words >= 3 * $zh) { print "en b $why\n" }
    else { print "both c mixed, $why\n" }'
}

# The quote for issue $1 in language $2 ("both": English, then Chinese).
quote_for() {
  ISSUE="$1"
  local langs="$2" out="" part
  [ "$langs" = both ] && langs="en zh-CN"
  for lang in $langs; do
    part="$(lines_for "$lang")"
    # A language whose notes don't mention it (a changeset without a translation): English.
    [ -n "$part" ] || [ "$lang" = en ] || part="$(lines_for en)"
    [ -n "$part" ] || continue
    [[ "$out" == *"$part"* ]] && continue
    out+="${out:+$'\n'}$part"
  done
  # Each line its own quoted paragraph.
  [ -n "$out" ] && sed 's/^/> /' <<<"$out" | sed '$!s/$/\n>/'
  return 0
}

for n in $numbers; do
  if ! issue="$(gh api "repos/$GH_REPO/issues/$n" \
    --jq '"\(has("pull_request")) \(.state) \(any(.labels[]; .name == "needs testing"))"' 2>&1)"; then
    # A discussion's number (#477), or a deleted issue's: nothing to comment on.
    if [[ "$issue" == *"(HTTP 404)"* || "$issue" == *"(HTTP 410)"* ]]; then
      echo "#$n: not an issue (a discussion, or deleted), skipped"
      continue
    fi
    echo "::error::#$n: $issue"
    exit 1
  fi
  read -r is_pr state testing <<<"$issue"
  if [ "$is_pr" = true ]; then
    echo "#$n: pull request, skipped"
    continue
  fi
  told="$(gh api --paginate "repos/$GH_REPO/issues/$n/comments" \
    --jq ".[] | select(.body | contains(\"$marker\") and contains(\"$seen\")) | .id")"
  if [ -n "$told" ]; then
    echo "#$n: already told, skipped"
    continue
  fi
  stable=false
  [[ "$marker" == *stable* ]] && stable=true
  say="$text"
  keep=false
  if $stable && [ "$testing" = true ]; then
    say="$ask"
    keep=true
  fi
  read -r lang rule why < <(gh api "repos/$GH_REPO/issues/$n" --jq '.body // ""' | pick_language)
  quote="$(quote_for "$n" "$lang")"
  comment="$say"
  [ -n "$quote" ] && comment+=$'\n\n'"$quote"
  if $dry_run; then
    echo "#$n ($state): language $lang, rule $rule ($why)"
    echo "#$n: would comment:"
    sed 's/^/    /' <<<"$comment"
    if $stable && ! $keep && [ "$state" = open ]; then
      echo "#$n: would close"
    fi
    continue
  fi
  # An issue that was converted to a discussion (or locked) takes no comments: note it and go on, so
  # one such issue doesn't keep the rest from being told.
  if ! gh issue comment "$n" --body "$comment"$'\n\n'"$marker"; then
    echo "::warning::#$n: can't be commented on (converted to a discussion or locked), skipped"
    continue
  fi
  if $keep; then
    echo "#$n: asked to try it, left open"
    continue
  fi
  if $stable; then
    gh issue edit "$n" --remove-label "fixed in next release" >/dev/null 2>&1 || true
    if [ "$state" = open ]; then
      gh issue close "$n" --reason completed
      echo "#$n: commented and closed"
      continue
    fi
  fi
  echo "#$n: commented"
done
