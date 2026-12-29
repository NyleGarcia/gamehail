//! The info card: what an answer was about, ready to draw.
//!
//! The engine builds one from what a question's lookups returned; the overlay's card and the
//! OBS pages draw it without knowing where any of it came from. Every text is finished: names
//! tidied, numbers grouped, units on. Nothing in it is the model's words. `docs/cards.md`
//! describes it for whoever draws one.

use serde::{Deserialize, Serialize};

/// The shape's version, in every card. A field that is added does not raise it.
pub const CARD_VERSION: u32 = 1;

/// What the card is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardKind {
    /// Carried by hand.
    Weapon,
    ShipWeapon,
    Armor,
    Ship,
    /// A ship's shield, cooler, power plant or quantum drive.
    Component,
    Ore,
    Plant,
    Commodity,
    Mission,
    /// A contract that takes things for things, as Wikelo's: what to bring, and what it gives.
    Trade,
    TradeRoute,
    /// A trade route run with one ship: what a load of its hold makes.
    TradeRun,
    /// What a ship holds: its SCU, grid by grid.
    Cargo,
    /// The ships that hold at least so much cargo, largest first.
    CargoShips,
    /// The number a mining scanner shows.
    Scan,
    /// Several things side by side: [`Card::columns`] is not empty.
    Comparison,
    /// What a thing is crafted from, slot by slot.
    Recipe,
    /// The boxes and places a thing is looted from.
    Loot,
    /// What one trade terminal pays and asks; [`Card::columns`] is not empty.
    Terminal,
    /// A faction's ranks, and where the player stands when the answer says.
    Reputation,
    /// What the shops at a place sell, or the places a wide one has shops in.
    Shop,
    /// The contracts that give a thing's blueprint, and the odds of each.
    Blueprint,
    /// One quantum trip: how far, and how long; with several drives [`Card::columns`] is not
    /// empty.
    Travel,
    /// A crime, or the crimes that match a word: felony or not, CrimeStat, the late fine.
    Crime,
    /// A place on the map: a planet, moon, belt or Lagrange point and what is found there, or
    /// the trade terminals at a place.
    Place,
    /// A surface site on a planet or moon (a compound, an outpost, a cave): who holds it, where
    /// it is, and the ship components it may have, as a table when the answer is about those.
    Site,
    /// Anything else with a name.
    #[default]
    #[serde(other)]
    Item,
}

/// How a value should stand out. A renderer that does not know a tone draws it as plain text:
/// the words always say it too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    /// The best that crafting gives.
    Better,
    /// Money.
    Price,
    /// Too old to rely on.
    Old,
    #[default]
    #[serde(other)]
    Plain,
}

/// One of at most two headline numbers.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Figure {
    pub value: String,
    pub label: String,
    /// The small print: unit and place. When there is one, the figure has the card's width
    /// to itself.
    pub detail: String,
    pub tone: Tone,
    /// `value` rests on a rule the game data does not confirm. The label says so as well.
    pub estimated: bool,
}

/// One line: a label and its value.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    /// Rows of one group belong together; a line is drawn where it changes. `stats`,
    /// `sources` or `prices`.
    pub group: String,
    pub label: String,
    pub value: String,
    /// What `value` becomes when crafted from the best materials; `""` for nothing.
    pub to: String,
    /// `to` rests on a rule the game data does not confirm; it then begins with `~`.
    pub estimated: bool,
    /// Small print under the value.
    pub detail: String,
    /// For `value`. `to` is always [`Tone::Better`].
    pub tone: Tone,
    /// In a comparison, one value per column, `""` where one has none, and `value` is empty.
    pub values: Vec<String>,
    /// In a comparison, what crafting makes of each of `values`, as `to`; `""` for nothing,
    /// and empty when crafting changes none of them.
    pub to_values: Vec<String>,
    /// In a comparison, the column whose one of `values` is the best; `None` when none is,
    /// or when there is no telling which way is better.
    pub best: Option<usize>,
    /// The same once each is crafted from the best materials.
    pub best_to: Option<usize>,
}

/// Where the card's prices are from.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Prices {
    /// Who reported them.
    pub source: String,
    /// The day of the oldest price on the card, `2026-12-19`; `""` when it is not known.
    pub updated: String,
    /// One of them is too old to rely on.
    pub stale: bool,
}

/// See the module docs. A text that is not known is `""`, a list is empty; nothing is
/// guessed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Card {
    /// [`CARD_VERSION`].
    pub version: u32,
    /// The same for every card about the same thing.
    pub id: String,
    pub kind: CardKind,
    pub name: String,
    /// `common`, `uncommon`, `rare`, `epic` or `legendary`: the name's colour. `""` when the
    /// data has none.
    pub tier: String,
    /// Under the name: what it is.
    pub subtitle: String,
    /// Beside the subtitle: size, or who offers it.
    pub aside: String,
    /// The name that was looked up, when the data only had something close to it. The card is
    /// then about the nearest match, and has to say so.
    pub nearest_to: String,
    pub figures: Vec<Figure>,
    /// The names being compared, for [`Row::values`]. Rows before the first one with values
    /// are no part of the table: they are drawn as on a card without columns. In the table, a
    /// row with a label alone (no `value`, no `values`) is a heading over the rows after it.
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
    /// Sentences about how to read the numbers.
    pub notes: Vec<String>,
    /// The game build the data is from: `5.0.205`.
    pub build: String,
    pub prices: Option<Prices>,
    /// `build` and `prices` as a sentence, to end the card with.
    pub footer: String,
    /// More is being looked up: the same card may come again with more in it.
    pub partial: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_from_a_newer_engine_still_reads() {
        let card: Card = serde_json::from_str(
            r#"{"version": 1, "kind": "creature", "name": "Kopion", "wings": 0,
                "figures": [{"value": "4", "tone": "sparkling"}]}"#,
        )
        .unwrap();
        assert_eq!((card.kind, card.name.as_str()), (CardKind::Item, "Kopion"));
        assert_eq!(card.figures[0].tone, Tone::Plain);
        assert!(!card.partial && card.prices.is_none());
    }
}
