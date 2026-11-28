from io import BytesIO
from unittest import TestCase
from unittest.mock import patch
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit
from urllib.request import Request

from setup import provision_nacos


class NacosProvisionTest(TestCase):
    def test_bootstrap_attaches_the_token_to_reads_and_writes(self):
        requests = []

        def respond(request, data=None, *, timeout):
            if isinstance(request, str):
                self.assertEqual(urlsplit(request).path, "/nacos/v1/auth/login")
                self.assertEqual(parse_qs(data.decode()), {"username": ["admin"], "password": ["fixture"]})
                return BytesIO(b'{"accessToken":"fixture-token"}')
            self.assertIsInstance(request, Request)
            self.assertEqual(request.get_header("Accesstoken"), "fixture-token")
            location = urlsplit(request.full_url)
            self.assertNotIn("fixture-token", location.query)
            requests.append((request.get_method(), location.path))
            if location.path.endswith("namespaces"):
                return BytesIO(b'{"data":[]}' if request.get_method() == "GET" else b"true")
            if request.get_method() == "GET":
                raise HTTPError(request.full_url, 404, "", {}, None)
            return BytesIO(b"true")

        with patch("setup.build_opener") as build:
            build.return_value.open.side_effect = respond
            provision_nacos(18848, "admin", "fixture")

        self.assertEqual([method for method, _ in requests], ["GET", "POST", "GET", "POST"])
