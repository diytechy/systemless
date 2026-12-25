"""The exporter tests use reviewed metadata and synthetic local paths only."""
from collections import Counter
from copy import deepcopy
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from scripts import export_spectre_catalog as exporter

CLOCKWERX = "clockwerx-personal-10"
# What an audit from the ClockWerx HTML5 line lists for ClockWerx; synthetic. That line lives in
# its own repository, and no HTML5 route is exported from here (WI-389).
HTML5_ROUTE = {
    "tier": 1, "controllerVerified": True, "physicalControllerVerified": False, "defaultVisible": True,
    "launchMode": "html5", "launchRoute": "/clockwerx-html5/",
}
QUALIFICATION = ("tier", "controllerVerified", "physicalControllerVerified", "defaultVisible",
                 "launchMode", "launchRoute", "profile", "nativeProfile")
# ClockWerx on its emulated route: the original game under systemless, not yet controller-qualified.
EMULATED_CLOCKWERX = {
    "tier": 3, "controllerVerified": False, "physicalControllerVerified": False, "defaultVisible": False,
    "launchMode": None, "launchRoute": "/clockwerx/",
    "profile": "profiles/systemless-clockwerx.json", "nativeProfile": "profiles/systemless-clockwerx.json",
}


def qualification(game):
    return {key: game[key] for key in QUALIFICATION}


class ExportSpectreCatalogTest(unittest.TestCase):
    def setUp(self):
        self.temp = TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.library = self.root / "installed"
        self.library.mkdir()
        self.audit = exporter.read_json(exporter.AUDIT)
        builtin = {game_id: image for image, _, game_id in exporter.BUILTINS}
        self.additions = []
        rows = []
        for game in self.audit["games"]:
            game_id, slug = game["id"], game["slug"]
            rows.append({"id": game_id, "route": f"/{slug}/",
                         "image_path": f"private/{builtin.get(game_id, slug)}.img",
                         "image_sha256": "0" * 64})
            if game_id not in builtin:
                self.additions.append({"id": game_id, "slug": slug, "executable_path": f"Volume/{slug}"})
        self.installed = {"schema_version": 1, "entries": rows}

    def html5_audit(self):
        audit = deepcopy(self.audit)
        next(game for game in audit["games"] if game["id"] == CLOCKWERX).update(HTML5_ROUTE)
        return audit

    def render(self, audit=None, legacy_title_match=False, **more):
        """Dev's export by default: its own audit."""
        return exporter.output_documents(
            audit or self.audit, self.installed, self.additions, exporter.native_controls(),
            self.library, self.root / "systemless.exe",
            "http://127.0.0.1:8087", legacy_title_match, **more,
        )

    @staticmethod
    def games(documents):
        return {game["slug"]: game for game in documents["catalog.json"]["games"]}

    def test_catalog_schema_route_evidence_and_batch_one_configs(self):
        outputs = self.render()
        catalog = outputs["catalog.json"]
        self.assertEqual(catalog["schema"], "systemless-spectre-catalog/1")
        self.assertEqual(len(catalog["games"]), 61)
        games = self.games(outputs)
        # A game counts as verified only on a route of its own that a controller was tried on.
        for game in catalog["games"]:
            if game["controllerVerified"]:
                self.assertEqual(game["launchMode"], "native", game["slug"])
                self.assertTrue(game["nativeProfile"], game["slug"])
        self.assertEqual(qualification(games["clockwerx"]), EMULATED_CLOCKWERX)
        self.assertEqual(sum(game["launchMode"] == "native" for game in games.values()), 49)
        for game in games.values():
            self.assertIn(game["tier"], [1, 2, 3])
            self.assertIn(game["controlArchetype"], "ABCDE")
            self.assertIn("art", game)
            self.assertIn(game["gameConfig"], outputs)
            self.assertEqual(game["tuning"], outputs[game["gameConfig"]]["tuning"])
            self.assertEqual(game["defaultVisible"], game["controllerVerified"])
        blobbo = outputs[games["blobbo"]["gameConfig"]]
        self.assertEqual(blobbo["screenSize"], [640, 480])
        self.assertTrue(blobbo["extraSavePaths"])
        self.assertTrue(blobbo["controls"]["pad"]["step"])
        self.assertTrue(outputs[games["clockwerx"]["gameConfig"]]["bootPatches"][1]["enforce"])

    def test_the_audit_carries_no_clockwerx_html5_route(self):
        # The ClockWerx HTML5 line lives in its own repository; its route and evidence stay there.
        text = exporter.AUDIT.read_text(encoding="utf-8")
        self.assertNotIn("clockwerx-html5", text)
        self.assertNotIn("trackAHtml5", text)
        self.assertEqual([game["slug"] for game in self.audit["games"] if game["launchMode"] == "html5"], [])
        counted = Counter(str(game["tier"]) for game in self.audit["games"])
        self.assertEqual(counted, {"2": 8, "3": 53})
        self.assertEqual({tier: count for tier, count in self.audit["tierCounts"].items() if count}, counted)

    def test_an_html5_route_in_an_audit_is_listed_on_the_emulated_route_unqualified(self):
        documents = self.render(self.html5_audit())
        clockwerx = self.games(documents)["clockwerx"]
        # The HTML5 route's tier and controller evidence do not pass to the emulated route.
        self.assertEqual(qualification(clockwerx), EMULATED_CLOCKWERX)
        # The whole export is dev's own: no HTML5 profile, nothing else changed.
        self.assertEqual(documents, self.render())
        self.assertNotIn("profiles/systemless-clockwerx-html5.json", documents)

    def test_profiles_match_runtime_bindings_without_reserved_buttons(self):
        documents = self.render()
        profiles = [doc for name, doc in documents.items() if name.startswith("profiles/")]
        self.assertEqual(len(profiles), 50)
        for profile in profiles:
            self.assertEqual(profile["schema"], "controller-overlay-profile/1")
            self.assertTrue(profile["match"]["windowTitleContains"])
            self.assertEqual(profile["match"]["processNames"], ["systemless.exe"])
            self.assertEqual(profile["picture"], "4:3")
            for section in profile["sections"]:
                for row in section["rows"]:
                    self.assertNotIn(row["input"], {"PS", "L1", "L2", "Share"})
        for game in documents["catalog.json"]["games"]:
            width, height = documents[game["gameConfig"]]["screenSize"]
            self.assertEqual(width * 3, height * 4, game["slug"])
        for number in (4, 6, 8, 16):
            with self.assertRaisesRegex(ValueError, "reserved"):
                exporter.checked_button(number)
        # Blobbo's pad in src/ottertube-games.json, its R3 kiosk exit left out.
        self.assertEqual(documents["profiles/systemless-blobbo.json"]["sections"][0]["rows"], [
            {"input": "Left stick / D-pad", "action": "Move one cell"},
            {"input": "Cross", "action": "Wait a turn"},
            {"input": "Circle", "action": "Drop carried item"},
            {"input": "Triangle", "action": "Restart level"},
            {"input": "R1", "action": "Load"},
            {"input": "R2", "action": "Save"},
            {"input": "Options", "action": "Restart level"},
        ])

    def test_every_startable_game_has_controls_a_launcher_can_show(self):
        documents = self.render()
        for game in documents["catalog.json"]["games"]:
            if game["launchMode"] != "native":
                continue
            config = documents[game["gameConfig"]]
            pad = config["controls"]["pad"]
            self.assertTrue(pad.get("directions") or config["controls"].get("mouse"), game["slug"])
            self.assertTrue(all(button["label"] for button in pad["buttons"].values()), game["slug"])
            for button in pad["buttons"].values():
                self.assertEqual(len({"key", "script"} & set(button)) >= 1, True, game["slug"])
                if "script" in button:
                    self.assertIn(button["script"], config["controls"]["scripts"], game["slug"])
            width, height = config["screenSize"]
            for steps in config["controls"].get("scripts", {}).values():
                for step in steps:
                    if "tap" in step:
                        self.assertTrue(0 <= step["tap"][0] < width and 0 <= step["tap"][1] < height, game["slug"])

    def test_a_shared_folder_is_named_as_every_computer_knows_it(self):
        private = self.library / "private"
        private.mkdir()
        (private / "polybrid-1-0-preview.png").write_bytes(b"")
        root = r"%SPECTRE_SHARE%\Systemless"
        documents = self.render(shared_root=root, startable_only=True)
        catalog = documents["catalog.json"]
        self.assertEqual(catalog["runtimeExe"], root + r"\bin\systemless.exe")
        self.assertEqual(len(catalog["games"]), 49)
        self.assertEqual({game["launchMode"] for game in catalog["games"]}, {"native"})
        self.assertNotIn("game-config/adventure.json", documents)
        self.assertNotIn("profiles/systemless-clockwerx.json", documents)
        game = self.games(documents)["polybrid-1-0"]
        folder = root + r"\catalog\game-config\private"
        self.assertEqual(game["imagePath"], folder + r"\polybrid-1-0.img")
        self.assertEqual(game["art"], folder + r"\polybrid-1-0-preview.png")
        for game in catalog["games"]:
            image = documents[game["gameConfig"]]["imagePath"]
            self.assertRegex(image, r"^private/[^/\\]+\.(img|kpk)$")
        self.assertNotIn(str(self.root), json.dumps(documents))

    def test_legacy_matches_do_not_select_a_game_by_process_alone(self):
        documents = self.render(legacy_title_match=True)
        for game in documents["catalog.json"]["games"]:
            if game["nativeProfile"]:
                config = documents[game["gameConfig"]]
                match = documents[game["nativeProfile"]]["match"]
                self.assertEqual(match["windowTitleContains"], [config["windowTitle"]])
                self.assertEqual(match["processNames"], [])

    def test_generation_is_byte_deterministic_and_protects_source(self):
        documents = self.render()
        first, second = self.root / "first", self.root / "second"
        manifest = self.library / "private-library.json"
        manifest.write_text(json.dumps(self.installed), encoding="utf-8")
        before = manifest.read_bytes()
        exporter.write_documents(documents, first, self.library, {manifest})
        exporter.write_documents(self.render(), second, self.library, {manifest})
        for name in documents:
            self.assertEqual((first / name).read_bytes(), (second / name).read_bytes(), name)
        with self.assertRaisesRegex(ValueError, "overlaps"):
            exporter.write_documents(documents, self.library / "export", self.library, {manifest})
        self.assertEqual(manifest.read_bytes(), before)


if __name__ == "__main__":
    unittest.main()
