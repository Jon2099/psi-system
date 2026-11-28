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

        agent = source("psi-agent/agent-service/src/business.rs")
        definitions = agent[agent.index("fn spec("):agent.index("pub fn name(")]
        agent_tools = dict(
            re.findall(r'\(\s*"([a-z_]+)",\s*"([a-z.]+\.read)"', definitions)
        )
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
