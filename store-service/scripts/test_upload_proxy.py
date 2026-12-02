from __future__ import annotations
import unittest
from upgrade_upload_proxy import upgrade_upload_limits


class ProxyLimitTests(unittest.TestCase):
    def config(self, limit="64m"):
        location="location /store-api/ {\n proxy_request_buffering off;\n client_max_body_size "+limit+";\n proxy_pass http://127.0.0.1:8200/;\n}"
        return "server { listen 80;\n"+location+"\n}\nserver { listen 443 ssl;\n"+location+"\n}\nserver {client_max_body_size 7m;}\n"

    def test_only_two_store_locations_change_and_repeated_update_is_identical(self):
        source=self.config()
        updated,count=upgrade_upload_limits(source)
        self.assertEqual(count,2)
        self.assertEqual(updated,source.replace("client_max_body_size 64m;","client_max_body_size 1024m;"))
        self.assertEqual(upgrade_upload_limits(updated),(updated,2))

    def test_unknown_limits_missing_streaming_nested_or_missing_locations_reject(self):
        for value in [self.config("32m"),self.config().replace("off;","on;"),self.config().replace("location /store-api/","location /other/",1),
                      self.config().replace("proxy_pass","location /nested/ {}\n proxy_pass",1),self.config().replace("64m;","64m;\nclient_max_body_size 64m;",1)]:
            with self.subTest(value=value),self.assertRaises(RuntimeError): upgrade_upload_limits(value)


if __name__=="__main__": unittest.main()
