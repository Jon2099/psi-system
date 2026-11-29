import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from agent_setup import configure_nacos_models, startup_file_digests


class NacosModelsTest(unittest.TestCase):
    def test_explicit_selection_persists_for_redeployment(self):
        values = {
            "PSI_AGENT_NACOS_USERNAME": "fixture-reader",
            "PSI_AGENT_NACOS_PASSWORD": "fixture-password",
            "PSI_AGENT_MODELS_FILE": "/run/psi/old-snapshot.json",
        }
        self.assertTrue(configure_nacos_models(values, requested=True))
        self.assertEqual(values["PSI_AGENT_MODELS_FROM_NACOS"], "true")
        self.assertNotIn("PSI_AGENT_MODELS_FILE", values)
        self.assertTrue(configure_nacos_models(values.copy(), requested=False))

    def test_nacos_selection_requires_both_private_credentials(self):
        for username, password, missing in (
            ("", "fixture-password", "USERNAME"),
            ("fixture-reader", " ", "PASSWORD"),
        ):
            with self.subTest(missing=missing):
                values = {
                    "PSI_AGENT_NACOS_USERNAME": username,
                    "PSI_AGENT_NACOS_PASSWORD": password,
                    "PSI_AGENT_MODELS_FILE": "/run/psi/existing.json",
                }
                original = values.copy()
                with self.assertRaisesRegex(ValueError, f"PSI_AGENT_NACOS_{missing}"):
                    configure_nacos_models(values, requested=True)
                self.assertEqual(values, original)

    def test_other_deployments_keep_their_existing_model_configuration(self):
        values = {
            "PSI_AGENT_NACOS_USERNAME": "fixture-runtime-reader",
            "PSI_AGENT_NACOS_PASSWORD": "fixture-password",
            "PSI_AGENT_MODELS_FILE": "/run/psi/models.json",
        }
        original = values.copy()
        self.assertFalse(configure_nacos_models(values, requested=False))
        self.assertEqual(values, original)


class StartupFilesTest(unittest.TestCase):
    def test_bound_startup_files_change_only_the_consumer_digest(self):
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            services = {}
            for role in ("api", "worker", "gateway"):
                folder = root / role
                folder.mkdir()
                (folder / "server.crt").write_text("certificate")
                services[f"agent-{role}"] = {
                    "environment": {"AGENT_MTLS_SERVER_CERT": "/run/psi/server.crt"},
                    "volumes": [{"type": "bind", "source": str(folder), "target": "/run/psi"}],
                }
            shared = root / "config"
            shared.mkdir()
            prompt = shared / "intent-system-prompt.txt"
            prompt.write_text("原提示词", encoding="utf-8")
            worker = services["agent-worker"]
            worker["volumes"].append({"type": "bind", "source": str(shared), "target": "/etc/psi-agent"})
            worker["environment"].update(
                AGENT_MODEL_PROMPT_FILE="/etc/psi-agent/intent-system-prompt.txt",
                AGENT_MODELS_FILE="/run/psi/models.json",
            )
            (root / "worker/models.json").write_text(json.dumps([{"key_file": "/run/psi/provider.key"}]))
            key = root / "worker/provider.key"
            key.write_text("fixture credential")
            baseline = startup_file_digests(services)

            (root / "worker/content.json").write_text('{"version":2}')
            (root / "api/server.crt").write_text("certificate")
            self.assertEqual(startup_file_digests(services), baseline)

            updated_prompt = shared / "prompt.next"
            updated_prompt.write_text("新版提示词", encoding="utf-8")
            updated_prompt.replace(prompt)
            updated = startup_file_digests(services)
            self.assertEqual({name for name in baseline if baseline[name] != updated[name]},
                             {"PSI_AGENT_WORKER_STARTUP_FILES_DIGEST"})

            key.write_text("replacement fixture credential")
            self.assertNotEqual(startup_file_digests(services)["PSI_AGENT_WORKER_STARTUP_FILES_DIGEST"],
                                updated["PSI_AGENT_WORKER_STARTUP_FILES_DIGEST"])

            updated = startup_file_digests(services)
            (root / "api/server.crt").write_text("new certificate")
            after_rotation = startup_file_digests(services)
            self.assertEqual({name for name in updated if after_rotation[name] != updated[name]},
                             {"PSI_AGENT_API_STARTUP_FILES_DIGEST"})

            prompt.write_text("\n")
            with self.assertRaisesRegex(ValueError, "系统提示词不能为空"):
                startup_file_digests(services)
