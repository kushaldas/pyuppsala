import time

import pytest


@pytest.fixture
def wait_for_contention():
    def wait(doc, detached_tokens):
        # The stream holds its read guard until the test releases its callback,
        # so the queued writer (and any reader behind it) cannot finish early.
        expected = (True, detached_tokens)
        deadline = time.monotonic() + 5
        while (state := doc._lock_contention_state()) != expected:
            if time.monotonic() >= deadline:
                pytest.fail(f"expected lock state {expected}, observed {state}")
            time.sleep(0.001)

    return wait
