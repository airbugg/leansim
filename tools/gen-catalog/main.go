// Command gen-catalog dumps simslim's service catalog (categories, features,
// and per-daemon descriptions) as JSON, so leansim's allowlist is generated
// from the upstream source of truth instead of copied by hand.
package main

import (
	"encoding/json"
	"os"

	simslim "github.com/mobai-app/simslim"
)

type catalog struct {
	Upstream   string             `json:"upstream"`
	Categories []simslim.Category `json:"categories"`
	Features   []simslim.Feature  `json:"features"`
}

func main() {
	out := catalog{
		Upstream:   os.Getenv("SIMSLIM_REV"),
		Categories: simslim.Categories,
		Features:   simslim.Features,
	}
	enc := json.NewEncoder(os.Stdout)
	enc.SetIndent("", "  ")
	if err := enc.Encode(out); err != nil {
		os.Stderr.WriteString(err.Error() + "\n")
		os.Exit(1)
	}
}
