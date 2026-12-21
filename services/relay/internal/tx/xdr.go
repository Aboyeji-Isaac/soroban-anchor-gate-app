package tx

import (
	"crypto/ed25519"
	"crypto/sha256"
	"encoding/base32"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"strings"
)

// Stellar XDR discriminants required to wrap an inner TransactionV1Envelope in
// a fee bump transaction. The relay intentionally hand-encodes this small
// subset of XDR instead of pulling in the full Stellar SDK, keeping the relay
// dependency-free as required by the repository's dependency policy.
const (
	// envelopeTypeTx is ENVELOPE_TYPE_TX, the only inner envelope type the
	// relay wraps. Legacy TransactionV0 envelopes are not produced by the
	// relay and are rejected explicitly.
	envelopeTypeTx int32 = 2
	// envelopeTypeTxFeeBump is ENVELOPE_TYPE_TX_FEE_BUMP.
	envelopeTypeTxFeeBump int32 = 5
	// keyTypeEd25519 is KEY_TYPE_ED25519 for a MuxedAccount.
	keyTypeEd25519 int32 = 0
	// maxDecoratedSignatures is the XDR bound on FeeBumpTransactionEnvelope
	// signatures<20>.
	maxDecoratedSignatures = 20

	// precondNone is PRECOND_NONE for Transaction.cond.
	precondNone int32 = 0
	// memoNone is MEMO_NONE for Transaction.memo.
	memoNone int32 = 0
	// operationTypeInvokeHostFunction is OperationType::INVOKE_HOST_FUNCTION.
	operationTypeInvokeHostFunction int32 = 24
	// hostFunctionTypeInvokeContract is HostFunctionType::HOST_FUNCTION_TYPE_INVOKE_CONTRACT.
	hostFunctionTypeInvokeContract int32 = 0
	// scAddressTypeAccount is SCAddressType::SC_ADDRESS_TYPE_ACCOUNT.
	scAddressTypeAccount int32 = 0
	// scAddressTypeContract is SCAddressType::SC_ADDRESS_TYPE_CONTRACT.
	scAddressTypeContract int32 = 1
	// scValU64 is SCValType::SCV_U64.
	scValU64 int32 = 5
	// scValAddress is SCValType::SCV_ADDRESS.
	scValAddress int32 = 18

	// strKeyVersionAccountID is the Stellar StrKey version byte for G... public keys.
	strKeyVersionAccountID byte = 6 << 3
	// strKeyVersionContractID is the Stellar StrKey version byte for C... contract IDs.
	strKeyVersionContractID byte = 2 << 3
	// defaultInvokeFee is the fallback inclusion fee in stroops when omitted.
	defaultInvokeFee uint32 = 100
)

// Errors returned while building a fee bump envelope.
var (
	// ErrEmptyNetworkPassphrase is returned when no Stellar network passphrase
	// is configured, which would make the derived transaction hash ambiguous.
	ErrEmptyNetworkPassphrase = errors.New("tx: network passphrase must not be empty")
	// ErrInvalidFeeSource is returned for a fee source key that is not a
	// 32-byte Ed25519 public key.
	ErrInvalidFeeSource = errors.New("tx: fee source must be a 32-byte ed25519 public key")
	// ErrInvalidFee is returned for a non-positive fee.
	ErrInvalidFee = errors.New("tx: fee bump fee must be greater than zero")
	// ErrInvalidSignature is returned for a signature that is not exactly one
	// 64-byte Ed25519 signature.
	ErrInvalidSignature = errors.New("tx: fee bump signature must be 64 bytes")
	// ErrInvalidContractID is returned when a Soroban contract ID is not a valid C... StrKey.
	ErrInvalidContractID = errors.New("tx: invalid Soroban contract ID")
	// ErrInvalidSourceAccount is returned when a transaction source public key is not 32 bytes.
	ErrInvalidSourceAccount = errors.New("tx: source public key must be 32-byte ed25519 public key")
	// ErrInvalidEscrowID is returned when an escrow ID is zero.
	ErrInvalidEscrowID = errors.New("tx: escrow ID must be greater than zero")
)

// ClaimRefundTxParams specifies inputs for constructing a Soroban claim_refund invocation envelope.
type ClaimRefundTxParams struct {
	ContractID     string
	SourcePublic   ed25519.PublicKey
	EscrowID       uint64
	SequenceNumber int64
	Fee            uint32
}

// DecodeContractID decodes a Stellar Soroban C... StrKey contract address into its 32-byte hash.
func DecodeContractID(contractID string) ([32]byte, error) {
	return decodeStrKey(contractID, strKeyVersionContractID)
}

// DecodeAccountID decodes a Stellar G... StrKey account address into its 32-byte Ed25519 public key.
func DecodeAccountID(accountID string) ([32]byte, error) {
	return decodeStrKey(accountID, strKeyVersionAccountID)
}

func decodeStrKey(encoded string, expectedVersion byte) ([32]byte, error) {
	var out [32]byte
	clean := strings.TrimSpace(encoded)
	if len(clean) != 56 {
		return out, fmt.Errorf("%w: expected 56-character StrKey, got %d", ErrInvalidContractID, len(clean))
	}

	raw, err := base32.StdEncoding.WithPadding(base32.NoPadding).DecodeString(clean)
	if err != nil {
		return out, fmt.Errorf("%w: invalid base32 encoding: %v", ErrInvalidContractID, err)
	}
	if len(raw) != 35 {
		return out, fmt.Errorf("%w: decoded length %d, expected 35", ErrInvalidContractID, len(raw))
	}
	if raw[0] != expectedVersion {
		return out, fmt.Errorf("%w: unexpected StrKey version byte 0x%02x", ErrInvalidContractID, raw[0])
	}

	expectedCRC := binary.LittleEndian.Uint16(raw[33:35])
	actualCRC := crc16XModem(raw[:33])
	if expectedCRC != actualCRC {
		return out, fmt.Errorf("%w: checksum mismatch", ErrInvalidContractID)
	}

	copy(out[:], raw[1:33])
	return out, nil
}

func crc16XModem(data []byte) uint16 {
	var crc uint16
	for _, b := range data {
		crc ^= uint16(b) << 8
		for i := 0; i < 8; i++ {
			if (crc & 0x8000) != 0 {
				crc = (crc << 1) ^ 0x1021
			} else {
				crc <<= 1
			}
		}
	}
	return crc
}

// BuildClaimRefundTx builds a base64-encoded ENVELOPE_TYPE_TX TransactionV1Envelope
// containing an InvokeHostFunctionOp invoking claim_refund(escrow_id, caller) on ContractID.
func BuildClaimRefundTx(params ClaimRefundTxParams) (string, error) {
	if len(params.SourcePublic) != ed25519.PublicKeySize {
		return "", ErrInvalidSourceAccount
	}
	if params.EscrowID == 0 {
		return "", ErrInvalidEscrowID
	}

	contractHash, err := DecodeContractID(params.ContractID)
	if err != nil {
		return "", err
	}

	fee := params.Fee
	if fee == 0 {
		fee = defaultInvokeFee
	}

	var callerKey [32]byte
	copy(callerKey[:], params.SourcePublic)

	var env xdrEncoder
	// TransactionEnvelope::ENVELOPE_TYPE_TX (2)
	env.int32(envelopeTypeTx)

	// Transaction.sourceAccount (MuxedAccount KEY_TYPE_ED25519)
	env.int32(keyTypeEd25519)
	env.fixed(params.SourcePublic)

	// Transaction.fee & seqNum
	env.uint32(fee)
	env.int64(params.SequenceNumber)

	// Transaction.cond (PRECOND_NONE) & memo (MEMO_NONE)
	env.int32(precondNone)
	env.int32(memoNone)

	// Transaction.operations<100>: 1 Operation
	env.int32(1)
	env.int32(0) // Operation.sourceAccount optional pointer = absent
	env.int32(operationTypeInvokeHostFunction)

	// InvokeHostFunctionOp.hostFunction (HOST_FUNCTION_TYPE_INVOKE_CONTRACT)
	env.int32(hostFunctionTypeInvokeContract)

	// InvokeContractArgs.contractAddress (SC_ADDRESS_TYPE_CONTRACT)
	env.int32(scAddressTypeContract)
	env.fixed(contractHash[:])

	// InvokeContractArgs.functionName (SCSymbol)
	env.str("claim_refund")

	// InvokeContractArgs.args<2>: (escrow_id: u64, caller: Address)
	env.int32(2)
	env.scValU64(params.EscrowID)
	env.scValAccountAddress(callerKey)

	// InvokeHostFunctionOp.auth<> (empty)
	env.int32(0)

	// Transaction.ext (v0)
	env.int32(0)

	// TransactionV1Envelope.signatures<20> (unsigned = 0 signatures)
	env.int32(0)

	return base64.StdEncoding.EncodeToString(env.buf), nil
}

// AttachTransactionSignature embeds a 64-byte Ed25519 DecoratedSignature into an unsigned
// base64 TransactionV1Envelope produced by BuildClaimRefundTx.
func AttachTransactionSignature(unsignedEnvelopeXDR string, publicKey ed25519.PublicKey, signature []byte) (string, error) {
	if len(publicKey) != ed25519.PublicKeySize {
		return "", ErrInvalidSourceAccount
	}
	if len(signature) != ed25519.SignatureSize {
		return "", ErrInvalidSignature
	}

	decoded, err := decodeInnerEnvelope(unsignedEnvelopeXDR)
	if err != nil {
		return "", err
	}
	if len(decoded) < 8 {
		return "", errors.New("tx: inner transaction envelope is truncated")
	}
	if sigCount := int32(binary.BigEndian.Uint32(decoded[len(decoded)-4:])); sigCount != 0 {
		return "", fmt.Errorf("tx: expected unsigned envelope with 0 signatures, got %d", sigCount)
	}

	var signed xdrEncoder
	signed.fixed(decoded[:len(decoded)-4])
	signed.int32(1)
	signed.fixed(publicKey[ed25519.PublicKeySize-4:])
	signed.opaque(signature)

	return base64.StdEncoding.EncodeToString(signed.buf), nil
}

// UnsignedFeeBump is a fee bump transaction body plus the hash that the fee
// source must sign. The body is kept as raw XDR so the same bytes are hashed
// and embedded in the submitted envelope.
type UnsignedFeeBump struct {
	feeSource ed25519.PublicKey
	body      []byte
	// Hash is the 32-byte Stellar transaction hash committed to by the fee
	// source signature.
	Hash [32]byte
}

// FeeBumpEnvelope is a signed fee bump transaction ready for submission to
// Soroban RPC via sendTransaction.
type FeeBumpEnvelope struct {
	// EnvelopeXDR is the base64-encoded TransactionEnvelope.
	EnvelopeXDR string
	// Hash is the hex-encoded hash of the fee bump transaction.
	Hash string
	// Fee is the total fee, in stroops, paid by the fee source.
	Fee int64
}

// NetworkID derives the Stellar network identifier from a network passphrase.
// The identifier is the SHA-256 digest of the passphrase and is prefixed to
// every transaction signature payload.
func NetworkID(passphrase string) [32]byte {
	return sha256.Sum256([]byte(passphrase))
}

// BuildFeeBump wraps the base64 TransactionV1Envelope in innerEnvelopeXDR in a
// fee bump transaction paying fee stroops, sourced from feeSource.
//
// The returned UnsignedFeeBump exposes Hash, which must be signed with the fee
// source key before the envelope can be assembled with Sign.
func BuildFeeBump(passphrase string, feeSource ed25519.PublicKey, fee int64, innerEnvelopeXDR string) (*UnsignedFeeBump, error) {
	if passphrase == "" {
		return nil, ErrEmptyNetworkPassphrase
	}
	if len(feeSource) != ed25519.PublicKeySize {
		return nil, ErrInvalidFeeSource
	}
	if fee <= 0 {
		return nil, ErrInvalidFee
	}

	inner, err := decodeInnerEnvelope(innerEnvelopeXDR)
	if err != nil {
		return nil, err
	}

	// FeeBumpTransaction ::= {
	//   MuxedAccount feeSource;
	//   int64        fee;
	//   union switch (EnvelopeType type) {
	//   case ENVELOPE_TYPE_TX: TransactionV1Envelope v1;
	//   } innerTx;
	//   union switch (int v) { case 0: void; } ext;
	// }
	//
	// The innerTx union discriminant is encoded before the inner envelope, and
	// a TransactionV1Envelope has the same layout as InnerTransaction, so the
	// signed inner envelope is embedded byte for byte.
	var feeBumpTx xdrEncoder
	feeBumpTx.int32(keyTypeEd25519)
	feeBumpTx.fixed(feeSource)
	feeBumpTx.int64(fee)
	feeBumpTx.int32(envelopeTypeTx)
	feeBumpTx.fixed(inner)
	feeBumpTx.int32(0) // FeeBumpTransaction.ext = v0

	// TransactionSignaturePayload ::= {
	//   Hash networkId;
	//   union switch (EnvelopeType type) {
	//   case ENVELOPE_TYPE_TX_FEE_BUMP: FeeBumpTransaction feeBump;
	//   } taggedTransaction;
	// }
	networkID := NetworkID(passphrase)
	var payload xdrEncoder
	payload.fixed(networkID[:])
	payload.int32(envelopeTypeTxFeeBump)
	payload.fixed(feeBumpTx.buf)

	return &UnsignedFeeBump{
		feeSource: append(ed25519.PublicKey(nil), feeSource...),
		body:      feeBumpTx.buf,
		Hash:      sha256.Sum256(payload.buf),
	}, nil
}

// Sign assembles the signed TransactionEnvelope for an UnsignedFeeBump.
// signature must be the 64-byte Ed25519 signature over u.Hash produced by the
// fee source key.
func (u *UnsignedFeeBump) Sign(signature []byte) (FeeBumpEnvelope, error) {
	if u == nil || len(u.body) == 0 {
		return FeeBumpEnvelope{}, errors.New("tx: fee bump transaction is not initialized")
	}
	if len(signature) != ed25519.SignatureSize {
		return FeeBumpEnvelope{}, ErrInvalidSignature
	}

	// TransactionEnvelope ::= union switch (EnvelopeType type) {
	// case ENVELOPE_TYPE_TX_FEE_BUMP: FeeBumpTransactionEnvelope feeBump;
	// }
	// FeeBumpTransactionEnvelope ::= {
	//   FeeBumpTransaction tx;
	//   DecoratedSignature signatures<20>;
	// }
	var envelope xdrEncoder
	envelope.int32(envelopeTypeTxFeeBump)
	envelope.fixed(u.body)
	envelope.int32(1) // exactly one fee source signature
	envelope.fixed(u.feeSource[ed25519.PublicKeySize-4:])
	envelope.opaque(signature)

	return FeeBumpEnvelope{
		EnvelopeXDR: base64.StdEncoding.EncodeToString(envelope.buf),
		Hash:        hex.EncodeToString(u.Hash[:]),
		Fee:         feeOfFeeBumpBody(u.body),
	}, nil
}

// decodeInnerEnvelope validates and decodes a base64 TransactionV1Envelope.
func decodeInnerEnvelope(innerEnvelopeXDR string) ([]byte, error) {
	if innerEnvelopeXDR == "" {
		return nil, errors.New("tx: inner transaction envelope XDR must not be empty")
	}
	decoded, err := base64.StdEncoding.DecodeString(innerEnvelopeXDR)
	if err != nil {
		return nil, fmt.Errorf("tx: inner transaction envelope is not valid base64: %w", err)
	}
	if len(decoded) < 8 {
		return nil, fmt.Errorf("tx: inner transaction envelope is truncated: %d bytes", len(decoded))
	}
	envelopeType := int32(binary.BigEndian.Uint32(decoded[:4]))
	if envelopeType != envelopeTypeTx {
		return nil, fmt.Errorf("tx: unsupported inner envelope type %d, expected ENVELOPE_TYPE_TX (%d)", envelopeType, envelopeTypeTx)
	}
	// A TransactionV1Envelope carries at least the transaction union arm and a
	// signature count, so anything shorter cannot be submitted.
	if len(decoded) <= 4 {
		return nil, errors.New("tx: inner transaction envelope has no transaction body")
	}
	return decoded, nil
}

// feeOfFeeBumpBody extracts the int64 fee from an encoded FeeBumpTransaction
// body: MuxedAccount feeSource (4-byte type + 32-byte key) then int64 fee.
func feeOfFeeBumpBody(body []byte) int64 {
	const feeOffset = 4 + ed25519.PublicKeySize
	if len(body) < feeOffset+8 {
		return 0
	}
	return int64(binary.BigEndian.Uint64(body[feeOffset : feeOffset+8]))
}

// xdrEncoder accumulates big-endian XDR bytes. Values are appended in place,
// so a copy must be taken before reusing a buffer.
type xdrEncoder struct {
	buf []byte
}

// int32 appends an XDR int.
func (e *xdrEncoder) int32(v int32) {
	e.buf = binary.BigEndian.AppendUint32(e.buf, uint32(v))
}

// uint32 appends an XDR unsigned int.
func (e *xdrEncoder) uint32(v uint32) {
	e.buf = binary.BigEndian.AppendUint32(e.buf, v)
}

// int64 appends an XDR hyper.
func (e *xdrEncoder) int64(v int64) {
	e.buf = binary.BigEndian.AppendUint64(e.buf, uint64(v))
}

// uint64 appends an XDR unsigned hyper.
func (e *xdrEncoder) uint64(v uint64) {
	e.buf = binary.BigEndian.AppendUint64(e.buf, v)
}

// str appends an XDR ASCII/UTF-8 string (length-prefixed and 4-byte padded).
func (e *xdrEncoder) str(s string) {
	e.opaque([]byte(s))
}

// scValU64 appends an SCVal::SCV_U64 element.
func (e *xdrEncoder) scValU64(v uint64) {
	e.int32(scValU64)
	e.uint64(v)
}

// scValAccountAddress appends an SCVal::SCV_ADDRESS for an Ed25519 account address.
func (e *xdrEncoder) scValAccountAddress(pubKey [32]byte) {
	e.int32(scValAddress)
	e.int32(scAddressTypeAccount)
	e.int32(keyTypeEd25519)
	e.fixed(pubKey[:])
}

// fixed appends fixed-length opaque data without a length prefix.
func (e *xdrEncoder) fixed(b []byte) {
	e.buf = append(e.buf, b...)
}

// opaque appends variable-length opaque data as a length-prefixed, 4-byte
// padded XDR vector.
func (e *xdrEncoder) opaque(b []byte) {
	e.int32(int32(len(b)))
	e.fixed(b)
	if rem := len(b) % 4; rem != 0 {
		e.fixed(make([]byte, 4-rem))
	}
}
