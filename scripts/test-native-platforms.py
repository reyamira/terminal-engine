#!/usr/bin/env python3
"""The native platform graph shares a library only between checks that build it identically."""

import sys
import unittest

sys.dont_write_bytecode = True
import ci_graph
import native_platforms


class SharedProducers(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.products = native_platforms.declarations(tuple(ci_graph.local_files()))

    def test_no_product_consumes_a_build_of_another_host_or_toolchain_image(self):
        for name, product in self.products.items():
            for dependency in product.get("dependencies", ()):
                other = self.products[dependency]
                self.assertEqual((product["target"], product["requires"]), (other["target"], other["requires"]), name)
                # Alpine products are built in the image of their own check.
                if product["target"].endswith("-musl"):
                    self.assertEqual(name.split("_")[0], dependency.split("_")[0], name)

    def test_both_checks_of_a_glibc_or_macos_host_compile_one_library(self):
        for host, value in native_platforms.HOSTS.items():
            if not value.musl:
                self.assertIn(f"native_{host}_library", self.products[f"node_{host}_sdk"]["dependencies"], host)


if __name__ == "__main__":
    unittest.main()
