// `npm run eval:golden -- --live [--k 3] [--max-usd 2] [--config <provider.toml>]`
// Apart from golden-run.ts, so its tests can import the runner without starting a run.
import { join } from "node:path";
import { main } from "./golden-run.ts";
import { runSecurity } from "./keychain.ts";
import { RESULTS_DIR } from "./paths.ts";

process.exitCode = await main(process.argv.slice(2), runSecurity, join(RESULTS_DIR, "golden"));
