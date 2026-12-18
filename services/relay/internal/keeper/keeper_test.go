package keeper

import (
	"context"
	"io"
	"log/slog"
	"math/big"
	"path/filepath"
	"testing"
	"time"

	"github.com/soroban-anchor-gate/relay/internal/store"
)

const validProfileHash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

type noopSigner struct{}

func (noopSigner) Sign(_ context.Context, _ []byte) ([]byte, error) {
	return make([]byte, 64), nil
}

func (noopSigner) PublicKey(_ context.Context) ([]byte, error) {
	return make([]byte, 32), nil
}

func TestDecodeEventPayload_ValidJSONAndDelimited(t *testing.T) {
	amount := new(big.Int).SetInt64(9800000)
	unlockTime := int64(1700000000)

	encoded, err := EncodeEventPayload(EscrowEventMetadata{
		EventID:        "evt-42",
		EscrowID:       42,
		UnlockTime:     unlockTime,
		ProfileHashHex: "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF",
		PayoutAmount:   amount,
		Status:         "FUNDED",
	})
	if err != nil {
		t.Fatalf("EncodeEventPayload unexpected error: %v", err)
	}

	details, err := decodeEventPayload(encoded)
	if err != nil {
		t.Fatalf("decodeEventPayload(JSON) failed: %v", err)
	}
	if details.EscrowID != 42 {
		t.Fatalf("expected EscrowID 42, got %d", details.EscrowID)
	}
	if details.UnlockTime != unlockTime {
		t.Fatalf("expected UnlockTime %d, got %d", unlockTime, details.UnlockTime)
	}
	if details.ProfileHashHex != validProfileHash {
		t.Fatalf("expected ProfileHashHex %s, got %s", validProfileHash, details.ProfileHashHex)
	}
	if details.PayoutAmount.Cmp(amount) != 0 {
		t.Fatalf("expected PayoutAmount %s, got %s", amount.String(), details.PayoutAmount.String())
	}

	// Verify numeric JSON payout_amount and created event_type also parse cleanly
	rawNumeric := `{"escrow_id":99,"unlock_time":1700000100,"profile_hash_hex":"` + validProfileHash + `","payout_amount":1500000000,"event_type":"created"}`
	numericDetails, err := decodeEventPayload(rawNumeric)
	if err != nil {
		t.Fatalf("decodeEventPayload(numeric JSON) failed: %v", err)
	}
	if numericDetails.EscrowID != 99 || numericDetails.PayoutAmount.Cmp(big.NewInt(1500000000)) != 0 {
		t.Fatalf("unexpected numeric details: %+v", numericDetails)
	}

	// Verify delimited format parsing
	delimited := "funded:77:1700000200:" + validProfileHash + ":42000000:evt-77"
	delimDetails, err := decodeEventPayload(delimited)
	if err != nil {
		t.Fatalf("decodeEventPayload(delimited) failed: %v", err)
	}
	if delimDetails.EscrowID != 77 || delimDetails.UnlockTime != 1700000200 || delimDetails.PayoutAmount.Cmp(big.NewInt(42000000)) != 0 {
		t.Fatalf("unexpected delimited details: %+v", delimDetails)
	}
}

func TestDecodeEventPayload_SkipsMalformedAndNonFundedWithoutPanic(t *testing.T) {
	cases := []struct {
		name    string
		payload string
	}{
		{name: "empty string", payload: ""},
		{name: "whitespace", payload: "   "},
		{name: "legacy opaque id", payload: "0000000001-0000000001"},
		{name: "invalid json", payload: "{bad-json"},
		{name: "empty json object", payload: "{}"},
		{name: "zero escrow_id", payload: `{"escrow_id":0,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100","status":"FUNDED"}`},
		{name: "negative unlock_time", payload: `{"escrow_id":1,"unlock_time":-5,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100","status":"FUNDED"}`},
		{name: "short profile hash", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"abcd","payout_amount":"100","status":"FUNDED"}`},
		{name: "non-hex profile hash", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz","payout_amount":"100","status":"FUNDED"}`},
		{name: "zero payout_amount", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"0","status":"FUNDED"}`},
		{name: "negative payout_amount", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"-500","status":"FUNDED"}`},
		{name: "non-numeric payout_amount", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"abc","status":"FUNDED"}`},
		{name: "non-funded status disbursed", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100","status":"DISBURSED"}`},
		{name: "non-funded status refunded", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100","status":"REFUNDED"}`},
		{name: "non-funded status disputed", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100","status":"DISPUTED"}`},
		{name: "non-funded event_type disbursed", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100","event_type":"disbursed"}`},
		{name: "missing status and event_type", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100"}`},
		{name: "delimited non-funded prefix", payload: "disbursed:1:1700000000:" + validProfileHash + ":100"},
		{name: "delimited too few fields", payload: "funded:1:1700000000"},
		{name: "delimited bad escrow id", payload: "funded:notanumber:1700000000:" + validProfileHash + ":100"},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			details, err := decodeEventPayload(tc.payload)
			if err == nil {
				t.Fatalf("expected error for %s, got %+v", tc.name, details)
			}
			if details != nil {
				t.Fatalf("expected nil details on error, got %+v", details)
			}
		})
	}
}

func TestKeeperQueryExpiredEscrows_ExpiredVsUnexpiredAndNonFunded(t *testing.T) {
	now := time.Now().Unix()
	st := store.NewMemoryStore(5000)

	// 1. Expired funded escrow -> must be returned with real parsed fields
	expiredAmount, _ := new(big.Int).SetString("250000000000000000000", 10) // > uint64
	_, err := StoreObservedEscrow(st, EscrowEventMetadata{
		EventID:        "evt-expired",
		EscrowID:       101,
		UnlockTime:     now - 3600,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   expiredAmount,
		Status:         "FUNDED",
	})
	if err != nil {
		t.Fatalf("store expired escrow: %v", err)
	}

	// 2. Boundary expired funded escrow (unlockTime == now) -> must be returned
	_, err = StoreObservedEscrow(st, EscrowEventMetadata{
		EventID:        "evt-boundary",
		EscrowID:       102,
		UnlockTime:     now,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(5000),
		Status:         "FUNDED",
	})
	if err != nil {
		t.Fatalf("store boundary escrow: %v", err)
	}

	// 3. Unexpired funded escrow (unlockTime > now) -> must NOT be returned
	_, err = StoreObservedEscrow(st, EscrowEventMetadata{
		EventID:        "evt-unexpired",
		EscrowID:       103,
		UnlockTime:     now + 3600,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(7500),
		Status:         "FUNDED",
	})
	if err != nil {
		t.Fatalf("store unexpired escrow: %v", err)
	}

	// 4. Non-funded expired escrow (DISBURSED) -> must be skipped
	_, err = StoreObservedEscrow(st, EscrowEventMetadata{
		EventID:        "evt-disbursed",
		EscrowID:       104,
		UnlockTime:     now - 7200,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(9000),
		Status:         "DISBURSED",
	})
	if err != nil {
		t.Fatalf("store disbursed escrow: %v", err)
	}

	// 5. Already completed in store -> must be skipped even though expired and FUNDED
	completedPayload, err := StoreObservedEscrow(st, EscrowEventMetadata{
		EventID:        "evt-completed",
		EscrowID:       105,
		UnlockTime:     now - 7200,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(9999),
		Status:         "FUNDED",
	})
	if err != nil {
		t.Fatalf("store completed escrow: %v", err)
	}
	if err := st.MarkCompleted(completedPayload); err != nil {
		t.Fatalf("mark completed: %v", err)
	}

	// 6. Malformed payloads in store -> must be skipped without panicking
	_ = st.RecordObserved("malformed-legacy-event-id")
	_ = st.RecordObserved("{corrupt-json")

	k := NewKeeper(
		"https://soroban-testnet.stellar.org",
		"CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT",
		st,
		noopSigner{},
		WithLogger(slog.New(slog.NewTextHandler(io.Discard, nil))),
	)

	expired, err := k.queryExpiredEscrowsAt(context.Background(), now)
	if err != nil {
		t.Fatalf("queryExpiredEscrowsAt failed: %v", err)
	}

	if len(expired) != 2 {
		t.Fatalf("expected exactly 2 expired funded escrows, got %d: %+v", len(expired), expired)
	}

	byID := make(map[uint64]EscrowState, len(expired))
	for _, esc := range expired {
		byID[esc.EscrowID] = esc
	}

	esc101, ok := byID[101]
	if !ok {
		t.Fatal("expected escrow 101 to be returned")
	}
	if esc101.UnlockTime != now-3600 {
		t.Fatalf("escrow 101 UnlockTime = %d, want %d", esc101.UnlockTime, now-3600)
	}
	if esc101.ProfileHash != validProfileHash {
		t.Fatalf("escrow 101 ProfileHash = %s, want %s", esc101.ProfileHash, validProfileHash)
	}
	if esc101.PayoutAmount.Cmp(expiredAmount) != 0 {
		t.Fatalf("escrow 101 PayoutAmount = %s, want %s", esc101.PayoutAmount.String(), expiredAmount.String())
	}
	if esc101.Status != "FUNDED" {
		t.Fatalf("escrow 101 Status = %q, want FUNDED", esc101.Status)
	}

	esc102, ok := byID[102]
	if !ok {
		t.Fatal("expected boundary escrow 102 to be returned")
	}
	if esc102.PayoutAmount.Cmp(big.NewInt(5000)) != 0 {
		t.Fatalf("escrow 102 PayoutAmount = %s, want 5000", esc102.PayoutAmount.String())
	}
}

func TestKeeperQueryExpiredEscrows_DurableStoreAndNilStore(t *testing.T) {
	storePath := filepath.Join(t.TempDir(), "keeper_state.json")
	durable, err := store.NewDurableFileStore(storePath, 100)
	if err != nil {
		t.Fatalf("NewDurableFileStore: %v", err)
	}
	defer func() { _ = durable.Close() }()

	past := time.Now().Unix() - 120
	future := time.Now().Unix() + 1200

	if _, err := StoreObservedEscrow(durable, EscrowEventMetadata{
		EscrowID:       55,
		UnlockTime:     past,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(123456),
		Status:         "FUNDED",
	}); err != nil {
		t.Fatalf("store durable past escrow: %v", err)
	}
	if _, err := StoreObservedEscrow(durable, EscrowEventMetadata{
		EscrowID:       56,
		UnlockTime:     future,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(654321),
		Status:         "FUNDED",
	}); err != nil {
		t.Fatalf("store durable future escrow: %v", err)
	}

	// Re-open durable store to verify persistence across restarts
	reloaded, err := store.NewDurableFileStore(storePath, 100)
	if err != nil {
		t.Fatalf("reload DurableFileStore: %v", err)
	}
	defer func() { _ = reloaded.Close() }()

	k := NewKeeper(
		"https://soroban-testnet.stellar.org",
		"CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT",
		reloaded,
		noopSigner{},
		WithLogger(slog.New(slog.NewTextHandler(io.Discard, nil))),
	)

	expired, err := k.queryExpiredEscrows(context.Background())
	if err != nil {
		t.Fatalf("queryExpiredEscrows failed: %v", err)
	}
	if len(expired) != 1 || expired[0].EscrowID != 55 {
		t.Fatalf("expected only escrow 55 after reload, got %+v", expired)
	}

	// Nil store must return error rather than panic
	nilKeeper := NewKeeper("https://soroban-testnet.stellar.org", "CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT", nil, noopSigner{})
	if _, err := nilKeeper.queryExpiredEscrows(context.Background()); err == nil {
		t.Fatal("expected error when eventStore is nil")
	}
}
