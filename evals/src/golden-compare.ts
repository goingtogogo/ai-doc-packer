// `npm run eval:compare -- <before.json> <after.json>`: which golden cases got better or worse.
import { readFileSync } from "node:fs";
import { compareResults, parseGoldenResult } from "./golden-results.ts";

function main(): number {
  const [before, after] = process.argv.slice(2);
  if (before === undefined || after === undefined) {
    console.error("usage: npm run eval:compare -- <before.json> <after.json>");
    return 2;
  }
  try {
    const read = (file: string) => parseGoldenResult(readFileSync(file, "utf8"), file);
    console.log(compareResults(read(before), read(after)));
    return 0;
  } catch (error) {
    console.error(error instanceof Error ? error.message : error);
    return 1;
  }
}

process.exitCode = main();
