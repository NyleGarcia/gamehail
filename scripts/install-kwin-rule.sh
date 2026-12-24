#!/usr/bin/env bash
# Ask KWin to keep the gamehail overlay above other windows, and to remember where it
# was dragged to.
#
# Wayland ignores client-side stay-on-top and client-side positioning alike, so both
# have to live in a KWin rule. Safe to re-run: it rewrites the one rule it owns.
set -euo pipefail

RULE="gamehail-overlay"
w() { kwriteconfig6 --file kwinrulesrc --group "$RULE" --key "$1" "$2"; }

w Description "gamehail overlay (managed by scripts/install-kwin-rule.sh)"
w title "gamehail-overlay"
w titlematch 1            # exact
w above true
w aboverule 2             # force
w positionrule 4          # remember: wherever it was last dragged to
w skiptaskbar true
w skiptaskbarrule 2
w skipswitcher true
w skipswitcherrule 2
w skippager true
w skippagerrule 2
w acceptfocus false       # never take the keyboard away from the game
w acceptfocusrule 2

# KWin (Plasma 6) only applies rules named in [General] Order.
order=$(kreadconfig6 --file kwinrulesrc --group General --key Order 2>/dev/null || true)
case ",$order," in
  *",$RULE,"*) ;;
  *) kwriteconfig6 --file kwinrulesrc --group General --key Order "${order:+$order,}$RULE" ;;
esac

qdbus6 org.kde.KWin /KWin reconfigure 2>/dev/null || true
echo "installed KWin rule [$RULE] - run the game in borderless-window mode for the overlay to show"
