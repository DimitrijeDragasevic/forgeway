module mf/svc

// The go line sets the GODEBUG defaults: from 1.24 on, multipathtcp defaults
// to 2 (MPTCP on listeners). A lower go line would turn the default back to 0
// and the MPTCP measurement would test nothing.
go 1.24
