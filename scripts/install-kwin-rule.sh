#!/usr/bin/env bash
# Ask KWin to keep the gamehail overlay above other windows, and to remember where it
# was dragged to.
#
# Wayland ignores client-side stay-on-top and client-side positioning alike, so both
# have to live in a KWin rule. "Above" is not enough: KWin lifts a focused fullscreen
# window (the game) to its Active layer, which covers Above, so the rule forces the
# Overlay layer. Safe to re-run: it rewrites only the rules it owns.
set -euo pipefail

RULE="gamehail-overlay"
LAB="gamehail-lab"
CARD="gamehail-info-card"
# The answer box and the info card, each with a remembered place of its own.
w() {
  kwriteconfig6 --file kwinrulesrc --group "$RULE" --key "$1" "$2"
  kwriteconfig6 --file kwinrulesrc --group "$CARD" --key "$1" "$2"
}

w Description "gamehail overlay (managed by scripts/install-kwin-rule.sh)"
kwriteconfig6 --file kwinrulesrc --group "$RULE" --key title "$RULE"
kwriteconfig6 --file kwinrulesrc --group "$CARD" --key title "$CARD"
w titlematch 1            # exact
w above true
w aboverule 2             # force
w layer overlay           # over a focused fullscreen game
w layerrule 2
w positionrule 4          # remember: wherever it was last dragged to
w skiptaskbar true
w skiptaskbarrule 2
w skipswitcher true
w skipswitcherrule 2
w skippager true
w skippagerrule 2
w acceptfocus false       # never take the keyboard away from the game
w acceptfocusrule 2

# The Open Lab Page window: over the game too, but a normal window otherwise, so it can
# be scrolled, moved and closed.
l() { kwriteconfig6 --file kwinrulesrc --group "$LAB" --key "$1" "$2"; }
l Description "gamehail lab page (managed by scripts/install-kwin-rule.sh)"
l wmclass "lab.starorg.tools"
l wmclassmatch 2          # substring: the browser adds the page and profile name
l wmclasscomplete false
l layer overlay
l layerrule 2

# KWin (Plasma 6) only applies rules named in [General] Order.
for rule in "$RULE" "$CARD" "$LAB"; do
  order=$(kreadconfig6 --file kwinrulesrc --group General --key Order 2>/dev/null || true)
  case ",$order," in
    *",$rule,"*) ;;
    *) kwriteconfig6 --file kwinrulesrc --group General --key Order "${order:+$order,}$rule" ;;
  esac
done

qdbus6 org.kde.KWin /KWin reconfigure 2>/dev/null || true
echo "installed KWin rules [$RULE], [$CARD] and [$LAB]"
