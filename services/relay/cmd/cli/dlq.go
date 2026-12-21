package main

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"net/http"
	"os"
	"strings"
	"text/tabwriter"
	"time"

	_ "github.com/lib/pq"
	"github.com/soroban-anchor-gate/relay/internal/dlq"
)

// dlqSubcommand is the CLI verb for dead-letter queue administration:
//
//	relay-cli dlq list [--status=pending|replayed|all] [--limit=100] [--format=table|json]
//	relay-cli dlq retry --id=123 [--anchor-url=https://anchor/payout]
const dlqSubcommand = "dlq"

// openDLQStore opens the DLQ store from DATABASE_URL. Replaced in tests.
var openDLQStore = func() (dlq.Store, func() error, error) {
	dbURL := os.Getenv("DATABASE_URL")
	if dbURL == "" {
		return nil, nil, errors.New("DATABASE_URL is required")
	}
	db, err := sql.Open("postgres", dbURL)
	if err != nil {
		return nil, nil, err
	}
	return dlq.NewPostgresStore(db), db.Close, nil
}

// newPayoutFunc builds the payout used to replay an entry. Replaced in tests.
var newPayoutFunc = func(anchorURL string) (dlq.PayoutFunc, error) {
	if anchorURL == "" {
		return nil, errors.New("--anchor-url or ANCHOR_PAYOUT_URL is required for retry")
	}
	client := &http.Client{Timeout: 30 * time.Second}
	return func(ctx context.Context, ev dlq.Event) error {
		req, err := http.NewRequestWithContext(ctx, http.MethodPost, anchorURL, strings.NewReader(ev.Payload))
		if err != nil {
			return err
		}
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("Idempotency-Key", ev.EventID)
		resp, err := client.Do(req)
		if err != nil {
			return err
		}
		defer resp.Body.Close()
		if resp.StatusCode < 200 || resp.StatusCode >= 300 {
			body, _ := io.ReadAll(io.LimitReader(resp.Body, 512))
			return &dlq.HTTPStatusError{Code: resp.StatusCode, Body: string(body)}
		}
		return nil
	}, nil
}

func runDLQ(args []string, stdout, stderr io.Writer) error {
	if len(args) == 0 {
		return errors.New("usage: relay-cli dlq [list|retry] [flags]")
	}
	store, closeFn, err := openDLQStore()
	if err != nil {
		return err
	}
	if closeFn != nil {
		defer closeFn()
	}
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()

	switch args[0] {
	case "list":
		return runDLQList(ctx, store, args[1:], stdout, stderr)
	case "retry":
		return runDLQRetry(ctx, store, args[1:], stdout, stderr)
	default:
		return fmt.Errorf("unknown dlq command %q (want list or retry)", args[0])
	}
}

func runDLQList(ctx context.Context, store dlq.Store, args []string, stdout, stderr io.Writer) error {
	fs := flag.NewFlagSet("relay-cli dlq list", flag.ContinueOnError)
	fs.SetOutput(stderr)
	status := fs.String("status", dlq.StatusPending, "filter by status: pending, replayed, or all")
	limit := fs.Int("limit", 100, "maximum entries to show")
	format := fs.String("format", "table", "output format: table or json")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *status == "all" {
		*status = ""
	} else if *status != dlq.StatusPending && *status != dlq.StatusReplayed {
		return fmt.Errorf("invalid --status %q", *status)
	}
	if *limit <= 0 {
		return fmt.Errorf("--limit must be positive")
	}
	events, err := store.List(ctx, *status, *limit)
	if err != nil {
		return err
	}
	switch *format {
	case "json":
		if events == nil {
			events = []dlq.Event{}
		}
		enc := json.NewEncoder(stdout)
		enc.SetIndent("", "  ")
		return enc.Encode(events)
	case "table":
		tw := tabwriter.NewWriter(stdout, 0, 4, 2, ' ', 0)
		fmt.Fprintln(tw, "ID\tEVENT_ID\tTYPE\tATTEMPTS\tSTATUS\tUPDATED\tERROR")
		for _, e := range events {
			trace := strings.ReplaceAll(e.ErrorTrace, "\n", " ")
			if len(trace) > 80 {
				trace = trace[:77] + "..."
			}
			fmt.Fprintf(tw, "%d\t%s\t%s\t%d\t%s\t%s\t%s\n", e.ID, e.EventID, e.EventType, e.AttemptCount, e.Status,
				e.UpdatedAt.UTC().Format(time.RFC3339), trace)
		}
		return tw.Flush()
	default:
		return fmt.Errorf("invalid --format %q", *format)
	}
}

func runDLQRetry(ctx context.Context, store dlq.Store, args []string, stdout, stderr io.Writer) error {
	fs := flag.NewFlagSet("relay-cli dlq retry", flag.ContinueOnError)
	fs.SetOutput(stderr)
	id := fs.Int64("id", 0, "DLQ entry id to replay (required)")
	anchorURL := fs.String("anchor-url", os.Getenv("ANCHOR_PAYOUT_URL"), "anchor payout endpoint")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *id <= 0 {
		return errors.New("--id must be a positive DLQ entry id")
	}
	payout, err := newPayoutFunc(*anchorURL)
	if err != nil {
		return err
	}
	router := dlq.NewRouter(store, payout, dlq.RouterConfig{})
	if err := router.Retry(ctx, *id); err != nil {
		return fmt.Errorf("retry %d: %w", *id, err)
	}
	fmt.Fprintf(stdout, "DLQ entry %d replayed successfully\n", *id)
	return nil
}
