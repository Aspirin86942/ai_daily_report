import unittest

from scripts.verify_rich_facts import FACTS, fixture_items


class FixtureItemsTests(unittest.TestCase):
    def test_frozen_version_sets_the_cap_with_missing_or_empty_context(self):
        sources = [{"source_id": key, "path": path, "text": " ".join(terms)}
                   for key, (path, terms) in FACTS.items()]
        with_context = [dict(source, context=[]) for source in sources]
        for version, expected_count in [(5, 5), (6, 8), (7, 8)]:
            with self.subTest(version=version):
                items = fixture_items(sources, version)
                self.assertEqual(len(items), expected_count)
                self.assertEqual(items, fixture_items(with_context, version))
