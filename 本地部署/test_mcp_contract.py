import re
import unittest
from pathlib import Path


WORKSPACE = Path(__file__).resolve().parents[1]


def source(path):
    return (WORKSPACE / path).read_text(encoding="utf-8")


class McpReadScopeContract(unittest.TestCase):
    def test_agent_tools_match_delegation_and_source_permissions(self):
        delegation = source("account-server/apps/api/src/delegation.rs")
        targets = {
            target: set(re.findall(r'"([a-z.]+\.read)"', scopes))
            for target, scopes in re.findall(r'"([a-z]+)-mcp" => &\[([^\]]+)\]', delegation)
        }
        self.assertEqual(targets.keys(), {"account", "psi", "finance", "payment"})

        agent = source("psi-agent/agent-service/src/business/tools.rs")
        definitions = agent[agent.index("fn spec("):agent.index("pub fn name(")]
        agent_tools = dict(
            re.findall(r'\(\s*"([a-z_]+)",\s*"([a-z.]+\.read)"', definitions)
        )
        args = {
            name: (set(re.findall(r'"(\w+)"', required)), set(re.findall(r'"(\w+)"', optional)))
            for name, required, optional in re.findall(
                r'\(\s*"([a-z_]+)",\s*"[a-z.]+",\s*&\[([^\]]*)\],\s*&\[([^\]]*)\]', definitions
            )
        }
        self.assertEqual(args.keys(), agent_tools.keys())
        bounds = source("psi-server/crates/application/src/report/mod.rs")
        self.assertEqual(re.search(r"const MAX_IDS: usize = (\d+)", agent)[1],
                         re.search(r"const MAX_REPORT_IDS: usize = (\d+)", bounds)[1])
        defaults = source("psi-web/src/config.ts").split("VITE_AGENT_SCOPES || [", 1)[1].split("]", 1)[0]
        default_scopes = set(re.findall(r"'([a-z.]+\.read)'", defaults))
        self.assertEqual(default_scopes, targets["psi"] | targets["finance"] | {"account.self.read"})
        for target, scopes in targets.items():
            with self.subTest(target=target):
                self.assertEqual(
                    {scope for scope in agent_tools.values() if scope.startswith(target + ".")},
                    scopes,
                )

        for target, path in [
            ("psi", "psi-server/crates/http/src/mcp/tools.rs"),
            ("finance", "finance-server/src/mcp.rs"),
        ]:
            definitions = re.findall(
                r'name:\s*"([a-z_]+)"[^}]*?scope:\s*"([a-z.]+\.read)"', source(path)
            )
            for block in re.findall(r'(?:Definition|FinanceTool) \{\s*name:\s*"([^}]+)\}', source(path)):
                tool = block.split('"', 1)[0]
                required = set(re.findall(r'"(\w+)"', re.search(r'required:\s*&\[([^\]]*)\]', block)[1]))
                fields = set(re.findall(r'"(\w+)"', re.search(r'(?:optional|fields):\s*&\[([^\]]*)\]', block)[1]))
                agent_required, agent_optional = args[tool]
                # Gateway deliberately accepts a subset (e.g. allocation by item only).
                self.assertLessEqual(required, agent_required, tool)
                self.assertLessEqual(agent_required | agent_optional, required | fields, tool)
                if target == "psi":
                    self.assertEqual((agent_required, agent_optional), (required, fields), tool)
            self.assertTrue(definitions, path)
            self.assertEqual({scope for _, scope in definitions}, targets[target])
            for tool, scope in definitions:
                with self.subTest(tool=tool):
                    self.assertEqual(agent_tools.get(tool), scope)

        account = source("account-server/apps/api/src/mcp.rs")
        account_tools = dict(re.findall(r'const (\w+)_TOOL: &str = "([a-z_]+)";', account))
        account_scopes = dict(re.findall(r'const (\w+)_SCOPE: &str = "([a-z.]+\.read)";', account))
        self.assertEqual(account_tools.keys(), account_scopes.keys())
        self.assertEqual(set(account_scopes.values()), targets["account"])
        for key, tool in account_tools.items():
            self.assertEqual(agent_tools.get(tool), account_scopes[key])


class AccountWireContract(unittest.TestCase):
    def test_finance_uses_a_wire_compatible_subset(self):
        for filename in ("account.proto", "directory.proto"):
            with self.subTest(filename=filename):
                provider = source(f"account-server/proto/{filename}")
                consumer = source(f"finance-server/proto/{filename}")
                package = r"package\s+([\w.]+);"
                self.assertEqual(re.search(package, consumer)[1], re.search(package, provider)[1])
                for kind, entry in [
                    ("message", r"((?:repeated\s+|optional\s+)?\w+)\s+(\w+)\s*=\s*(\d+)\s*;"),
                    ("service", r"rpc\s+(\w+)\s*\((\w+)\)\s*returns\s*\((\w+)\)\s*;"),
                ]:
                    declaration = rf"{kind}\s+(\w+)\s*\{{([^}}]*)\}}"
                    provided = dict(re.findall(declaration, provider))
                    for name, body in re.findall(declaration, consumer):
                        with self.subTest(name=name):
                            self.assertIn(name, provided)
                            fields = set(re.findall(entry, body))
                            self.assertTrue(fields)
                            self.assertLessEqual(fields, set(re.findall(entry, provided[name])))


class AgentStorageContract(unittest.TestCase):
    def test_execution_and_summary_limits_match_schema(self):
        schema = source("psi-agent/agent-service/migrations/0001_agent.sql")
        ledger = source("psi-agent/agent-service/src/tool_ledger.rs")
        history = source("psi-agent/agent-service/src/history.rs")
        calls = int(re.search(r"const LIMIT: i64 = (\d+);", ledger)[1])
        summary = int(re.search(r"const SUMMARY_ITEM_LIMIT: usize = (\d+);", history)[1])
        self.assertIn(f"step_no between 0 and {calls}", schema)
        self.assertIn(f"position between 0 and {calls - 1}", schema)
        self.assertIn(f"jsonb_array_length(items) <= {summary}", schema)
