"""Register one discoverable test for each recorded collector outcome."""

import sys

from test_support.exception_outcome import comparable


def add_collector_tests(test_class, cases, module, run_case):
    def golden_test(case):
        def test(self):
            expected = case["expected"]
            if sys.version_info < (3, 14):
                expected = case.get("expected_before_py314", expected)
            actual = run_case(module, case)
            self.assertEqual(comparable(expected, actual), actual)

        return test

    for case in cases:
        name = "test_" + case["name"]
        if hasattr(test_class, name):
            raise ValueError(f"Duplicate golden case: {name}")
        test = golden_test(case)
        test.__name__ = name
        setattr(test_class, name, test)
