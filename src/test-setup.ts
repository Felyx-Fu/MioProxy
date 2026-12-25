import { configure } from "@testing-library/react";

// App-level tests render the full shell and wait on mocked IPC round-trips.
// The default 1s async-util timeout flakes on loaded CI runners even though
// every wait is condition-based (waitFor/findBy), so allow more headroom.
configure({ asyncUtilTimeout: 5000 });
