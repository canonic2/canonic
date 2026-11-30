from datetime import datetime, timedelta, timezone
import unittest

from triage import intake_labels, label_changes, load_config, needs_info_action, product_for_title

CONFIG = load_config()
NOW = datetime(2026, 12, 1, tzinfo=timezone.utc)


class LabelConfigTests(unittest.TestCase):
    def test_labels_are_unique_and_well_formed(self):
        names = [label["name"].lower() for label in CONFIG["labels"]]
        self.assertEqual(len(names), len(set(names)))
        for label in CONFIG["labels"]:
            with self.subTest(label=label["name"]):
                self.assertRegex(label["color"], r"^[0-9a-f]{6}$")
                self.assertTrue(0 < len(label["description"]) <= 100)

    def test_every_referenced_label_is_defined(self):
        names = {label["name"] for label in CONFIG["labels"]}
        referenced = set(CONFIG["title_prefixes"].values()) | set(CONFIG["triaged_labels"])
        referenced |= {"needs-triage", CONFIG["needs_info"]["label"]}
        self.assertEqual(referenced - names, set())


class LabelChangesTests(unittest.TestCase):
    def test_missing_labels_are_created_and_changed_ones_updated(self):
        wanted = [{"name": "P1", "color": "d93f0b", "description": "High"},
                  {"name": "P2", "color": "fbca04", "description": "Normal"}]
        existing = [{"name": "p1", "color": "D93F0B", "description": "High"},
                    {"name": "wontfix", "color": "ffffff", "description": ""}]
        create, update = label_changes(wanted, existing)
        self.assertEqual([label["name"] for label in create], ["P2"])
        self.assertEqual(update, [])

    def test_a_changed_description_is_updated(self):
        create, update = label_changes([{"name": "P0", "color": "b60205", "description": "New"}],
                                       [{"name": "P0", "color": "b60205", "description": "Old"}])
        self.assertEqual((create, [label["name"] for label in update]), ([], ["P0"]))


class IntakeTests(unittest.TestCase):
    def test_title_prefix_selects_the_product(self):
        self.assertEqual(product_for_title("[Shield] Something", CONFIG["title_prefixes"]), "product: shield")
        self.assertEqual(product_for_title("  [hub] lower case", CONFIG["title_prefixes"]), "product: hub")
        self.assertIsNone(product_for_title("Hub skips hooks", CONFIG["title_prefixes"]))

    def test_new_issue_gets_product_and_needs_triage(self):
        self.assertEqual(intake_labels("[Hub] x", [], "opened", CONFIG), ["product: hub", "needs-triage"])

    def test_existing_choices_are_kept(self):
        self.assertEqual(intake_labels("[Hub] x", ["product: shield", "P2"], "opened", CONFIG), [])

    def test_edits_add_a_product_but_never_reopen_triage(self):
        self.assertEqual(intake_labels("[Testrun] x", [], "edited", CONFIG), ["product: testrun"])


class NeedsInfoTests(unittest.TestCase):
    def action(self, updated_days_ago, nudged_days_ago=None):
        nudged = None if nudged_days_ago is None else NOW - timedelta(days=nudged_days_ago)
        return needs_info_action(NOW - timedelta(days=updated_days_ago), nudged, NOW, 14, 7)

    def test_quiet_issue_is_nudged_then_closed(self):
        self.assertIsNone(self.action(13))
        self.assertEqual(self.action(14), "nudge")
        self.assertIsNone(self.action(6, 6))
        self.assertEqual(self.action(7, 7), "close")

    def test_activity_after_the_nudge_keeps_the_issue_open(self):
        self.assertIsNone(self.action(1, 10))


if __name__ == "__main__":
    unittest.main()
